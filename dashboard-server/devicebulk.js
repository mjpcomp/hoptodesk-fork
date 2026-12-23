'use strict';

// Bulk and single device removal with confirmation, and bulk Backstage and wake actions.
// Loaded before admins.js, which checks the permission of each action. The device scope is checked here.
const OPS = {
  restart_hoptodesk: { strong: false },
  flush_dns: { strong: false },
  clear_temp_files: { strong: false },
  run_update_check: { strong: false },
  update_client: { strong: true },
  reboot_device: { strong: true },
  shutdown_device: { strong: true }
};
const MAX_REMOVE = 200;
const MAX_REMOTE = 100;
const PARALLEL = 8;
const fail = (error, extra) => Object.assign({ success: false, error }, extra || {});

module.exports = function install({ db, sockets, adminActions, enrollment, now }) {
  const audit = (user, deviceId, action, detail, result) => {
    db.prepare('INSERT INTO audit (at, user, device_id, action, detail, result) VALUES (?,?,?,?,?,?)')
      .run(now(), String(user || ''), String(deviceId || ''), action, String(detail || '').slice(0, 500), String(result || ''));
  };
  const baseDelete = adminActions.deleteDevice;
  const baseBackstage = adminActions.backstage;
  const baseWake = adminActions.wakeDevice;
  if (!baseDelete) console.warn('devicebulk: deleteDevice was not found, removal is unavailable');
  if (!baseBackstage) console.warn('devicebulk: backstage was not found, bulk Backstage is unavailable');
  if (!baseWake) console.warn('devicebulk: wakeDevice was not found, bulk wake is unavailable');

  const allowed = (a, id) => {
    if (enrollment && enrollment.isQuarantined(id)) return !!a.reviewer;
    if (a.scope.all) return true;
    const gs = db.prepare('SELECT group_id FROM device_group_map WHERE device_id = ?').all(String(id)).map((r) => r.group_id);
    return gs.length === 0 ? a.scope.ungrouped : gs.some((g) => a.scope.groups.has(g));
  };
  const idList = (i, max) => {
    const raw = Array.isArray(i.device_ids) ? i.device_ids : [];
    const ids = [...new Set(raw.map((x) => String(x)).filter((x) => /^[0-9A-Za-z_.@-]{1,40}$/.test(x)))];
    if (!ids.length) return { error: 'select at least one device' };
    if (ids.length > max) return { error: 'select at most ' + max + ' devices at a time' };
    for (const id of ids) {
      if (!db.prepare('SELECT 1 AS x FROM devices WHERE device_id = ?').get(id)) return { error: 'unknown device ' + id };
      if (!allowed(i._admin, id)) return { error: 'device ' + id + ' is outside your scope' };
    }
    return { ids };
  };
  const nameOf = (id) => {
    const d = db.prepare('SELECT name, computer_name FROM devices WHERE device_id = ?').get(id);
    return d ? (d.name || d.computer_name || id) : id;
  };
  async function pool(items, fn) {
    const out = [];
    let next = 0;
    const worker = async () => {
      while (next < items.length) {
        const mine = next++;
        try { out[mine] = await fn(items[mine]); } catch (e) { out[mine] = { ok: false, error: e.message }; }
      }
    };
    await Promise.all(Array.from({ length: Math.min(PARALLEL, items.length) }, worker));
    return out;
  }

  function removeOne(id, user, via) {
    const d = db.prepare('SELECT name, computer_name, local_ip FROM devices WHERE device_id = ?').get(id);
    if (!d) return { ok: false, error: 'not found' };
    const groups = db.prepare('SELECT g.name FROM device_group_map m JOIN policy_groups g ON g.id = m.group_id WHERE m.device_id = ?').all(id).map((r) => r.name);
    const online = sockets.has(id);
    baseDelete({ device_id: id, _user: user });
    for (const t of ['device_group_map', 'device_secrets', 'device_policy', 'device_enrollment']) {
      try { db.prepare('DELETE FROM ' + t + ' WHERE device_id = ?').run(id); } catch (e) { /* the table is not there */ }
    }
    audit(user, id, 'device_removed', (d.name || d.computer_name || id) + ', ip ' + (d.local_ip || '-') + ', groups ' + (groups.join(' + ') || 'none') +
      (online ? ', online and told to unlink' : ', offline and not told') + via, 'ok');
    return { ok: true };
  }

  if (baseDelete) {
    adminActions.deleteDevice = (i) => {
      const id = String(i.device_id || '');
      if (String(i.confirm_id || '') !== id || !id) return fail('type the device ID to confirm the removal', { code: 'confirm_required' });
      const r = removeOne(id, i._user, '');
      return r.ok ? { success: true } : { success: false, code: 'not_found' };
    };

    adminActions.removeDevices = (i) => {
      const l = idList(i, MAX_REMOVE);
      if (l.error) return fail(l.error);
      if (Number(i.confirm_count) !== l.ids.length) return fail('type the number of devices (' + l.ids.length + ') to confirm', { code: 'confirm_required' });
      let removed = 0;
      for (const id of l.ids) if (removeOne(id, i._user, ', bulk of ' + l.ids.length).ok) removed++;
      audit(i._user, '', 'bulk_remove', removed + ' of ' + l.ids.length + ' devices removed', 'ok');
      return { success: true, removed, requested: l.ids.length };
    };
  }

  if (baseBackstage) {
    adminActions.backstageMany = async (i) => {
      const op = String(i.operation || '');
      if (!Object.prototype.hasOwnProperty.call(OPS, op)) return fail('that operation is not available for several devices at once');
      const l = idList(i, MAX_REMOTE);
      if (l.error) return fail(l.error);
      if (enrollment && l.ids.some((id) => enrollment.isQuarantined(id))) return fail('some of these devices are in quarantine: approve them first');
      if (OPS[op].strong && Number(i.confirm_count) !== l.ids.length) return fail('type the number of devices (' + l.ids.length + ') to confirm', { code: 'confirm_required' });
      const results = await pool(l.ids, async (id) => {
        if (!sockets.has(id)) return { id, status: 'offline' };
        const r = await baseBackstage({ device_id: id, operation: op, confirm: true, _user: i._user, _admin: i._admin });
        const bad = !r || !r.success || (r.exit_code != null && Number(r.exit_code) !== 0);
        return { id, status: bad ? 'failed' : 'done', error: bad ? String((r && (r.error || r.code)) || 'no answer').slice(0, 120) : '' };
      });
      const count = (s) => results.filter((x) => x.status === s).length;
      audit(i._user, '', 'bulk_backstage', op + ': ' + count('done') + ' done, ' + count('failed') + ' failed, ' + count('offline') + ' offline of ' + l.ids.length, count('failed') ? 'partial' : 'ok');
      return {
        success: true, done: count('done'), failed: count('failed'), offline: count('offline'), requested: l.ids.length,
        problems: results.filter((x) => x.status !== 'done').slice(0, 20).map((x) => ({ device_id: x.id, name: nameOf(x.id), status: x.status, error: x.error || '' }))
      };
    };
  }

  if (baseWake) {
    adminActions.wakeDevices = async (i) => {
      const l = idList(i, MAX_REMOTE);
      if (l.error) return fail(l.error);
      if (enrollment && l.ids.some((id) => enrollment.isQuarantined(id))) return fail('some of these devices are in quarantine: approve them first');
      const results = await pool(l.ids, async (id) => {
        const r = await baseWake({ device_id: id, _user: i._user, _admin: i._admin });
        return { id, ok: !!(r && r.success), error: r && r.success ? '' : String((r && (r.error || r.code)) || 'failed').slice(0, 120) };
      });
      const ok = results.filter((x) => x.ok).length;
      audit(i._user, '', 'bulk_wake', ok + ' of ' + l.ids.length + ' wake requests sent', ok === l.ids.length ? 'ok' : 'partial');
      return { success: true, sent: ok, requested: l.ids.length, problems: results.filter((x) => !x.ok).slice(0, 20).map((x) => ({ device_id: x.id, name: nameOf(x.id), error: x.error })) };
    };
  }

  // Numbers for the sidebar: devices this admin can see, how many are online, and how many wait for approval.
  adminActions.getCounts = (i) => {
    const a = i._admin;
    const groupsOf = new Map();
    for (const r of db.prepare('SELECT device_id, group_id FROM device_group_map').all()) {
      const k = String(r.device_id);
      if (!groupsOf.has(k)) groupsOf.set(k, []);
      groupsOf.get(k).push(r.group_id);
    }
    let devices = 0;
    let online = 0;
    let waiting = 0;
    for (const r of db.prepare('SELECT device_id FROM devices').all()) {
      const id = String(r.device_id);
      const gs = groupsOf.get(id) || [];
      const q = !!(enrollment && enrollment.isQuarantined(id));
      let ok;
      if (q) ok = !!a.reviewer;
      else if (a.scope.all) ok = true;
      else ok = gs.length === 0 ? a.scope.ungrouped : gs.some((g) => a.scope.groups.has(g));
      if (!ok) continue;
      devices++;
      if (sockets.has(id)) online++;
      if (q) waiting++;
    }
    return { success: true, devices, online, waiting };
  };
};
