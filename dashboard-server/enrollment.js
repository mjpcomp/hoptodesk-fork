'use strict';
const crypto = require('crypto');

// New-device quarantine and invite code management.
// Loaded after policy.js (groups) and before admins.js, which enforces the permissions and the quarantine visibility rule.
const EVENTS = ['device.quarantined', 'device.reenrolled', 'device.enrolled', 'invite.revoked'];
const GROUP_NAMES = ['New devices', 'New devices (quarantine)', 'Quarantine'];
const DEFAULT_WEBHOOK = { enabled: false, url: '', secret: '', format: 'json', events: EVENTS.slice() };
const isTrue = (v) => v === true || v === 'true';
const str = (v, max) => String(v == null ? '' : v).trim().slice(0, max);
const rand = (n) => crypto.randomBytes(n).toString('hex');
const fail = (error, extra) => Object.assign({ success: false, error }, extra || {});
const safeEq = (a, b) => {
  const x = Buffer.from(String(a));
  const y = Buffer.from(String(b));
  return x.length === y.length && crypto.timingSafeEqual(x, y);
};
const HOUR = 3600000;

module.exports = function install({ db, sockets, adminActions, deviceActions, parse, now }) {
  for (const col of ['label TEXT', 'expires_at INTEGER', 'max_uses INTEGER', 'uses INTEGER NOT NULL DEFAULT 0', 'last_used INTEGER',
    'skip_quarantine INTEGER NOT NULL DEFAULT 0', 'group_id INTEGER', 'created_by TEXT']) {
    try { db.exec('ALTER TABLE invites ADD COLUMN ' + col); } catch (e) { /* the column exists */ }
  }
  db.exec(`
    CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS device_enrollment (
      device_id TEXT PRIMARY KEY, invite_code TEXT, enrolled_at INTEGER NOT NULL, reenrolled INTEGER NOT NULL DEFAULT 0,
      previous_groups TEXT NOT NULL DEFAULT '[]', approved_by TEXT, approved_at INTEGER
    );
  `);

  const audit = (user, deviceId, action, detail, result) => {
    db.prepare('INSERT INTO audit (at, user, device_id, action, detail, result) VALUES (?,?,?,?,?,?)')
      .run(now(), String(user || ''), String(deviceId || ''), action, String(detail || '').slice(0, 500), String(result || ''));
  };

  for (const col of ['quarantine_reason TEXT', 'quarantined_at INTEGER']) {
    try { db.exec('ALTER TABLE device_enrollment ADD COLUMN ' + col); } catch (e) { /* the column exists */ }
  }

  // ---- Settings (stored in the database, changed from the Enrollment page) ----
  const readSettings = () => {
    const r = db.prepare(`SELECT value FROM settings WHERE key = 'enrollment'`).get();
    const s = r ? (parse(r.value) || {}) : {};
    return {
      quarantine: s.quarantine !== false,
      group_id: Number.isInteger(s.group_id) ? s.group_id : null,
      reviewers: Array.isArray(s.reviewers) ? s.reviewers.map(String) : [],
      webhook: Object.assign({}, DEFAULT_WEBHOOK, s.webhook)
    };
  };
  const cache = { at: 0, s: null, set: new Set() };
  const state = () => {
    const t = Date.now();
    if (cache.s && t - cache.at < 1000) return cache;
    const s = readSettings();
    cache.s = s;
    cache.set = new Set(s.group_id ? db.prepare('SELECT device_id FROM device_group_map WHERE group_id = ?').all(s.group_id).map((r) => String(r.device_id)) : []);
    cache.at = t;
    return cache;
  };
  const writeSettings = (s) => {
    db.prepare(`INSERT INTO settings (key, value) VALUES ('enrollment', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value`).run(JSON.stringify(s));
    cache.at = 0;
  };

  function ensureGroup() {
    const s = readSettings();
    if (s.group_id && db.prepare('SELECT 1 AS x FROM policy_groups WHERE id = ?').get(s.group_id)) return s.group_id;
    // An existing group is never adopted, because adopting it would hide its devices.
    let name = GROUP_NAMES.find((n) => !db.prepare('SELECT 1 AS x FROM policy_groups WHERE name = ?').get(n));
    if (!name) name = 'New devices ' + rand(3);
    const id = Number(db.prepare('INSERT INTO policy_groups (name, policy) VALUES (?,?)').run(name, '{}').lastInsertRowid);
    s.group_id = id;
    writeSettings(s);
    return id;
  }
  ensureGroup();

  const isQuarantined = (id) => state().set.has(String(id));
  const anyQuarantined = () => state().set.size > 0;
  const groupId = () => state().s.group_id;
  const isReviewer = (name) => state().s.reviewers.some((r) => r.toLowerCase() === String(name || '').toLowerCase());

  // The group functions of policy.js, taken before admins.js wraps them. They apply the policy to the device.
  const baseAdd = adminActions.addDeviceToGroup;
  const baseRemove = adminActions.removeDeviceFromGroup;
  const baseDeleteGroup = adminActions.deleteGroup;

  // ---- Webhook ----
  async function deliver(w, event, payload, attempts) {
    const body = JSON.stringify(w.format === 'slack'
      ? { text: '[' + event + '] ' + (payload.text || '') }
      : Object.assign({ event, at: new Date().toISOString() }, payload));
    const headers = { 'Content-Type': 'application/json', 'X-Event': event };
    if (w.secret) headers['X-Signature'] = 'sha256=' + crypto.createHmac('sha256', w.secret).update(body).digest('hex');
    let last = '';
    for (let n = 1; n <= attempts; n++) {
      try {
        const r = await fetch(w.url, { method: 'POST', headers, body, signal: AbortSignal.timeout(10000) });
        if (r.ok) return { ok: true, status: r.status };
        last = 'HTTP ' + r.status;
      } catch (e) {
        last = e.message;
      }
      if (n < attempts) await new Promise((res) => setTimeout(res, n * 2000));
    }
    return { ok: false, error: last };
  }
  function notify(event, payload) {
    const w = readSettings().webhook;
    if (!w.enabled || !w.url || !w.events.includes(event)) return;
    deliver(w, event, payload, 3)
      .then((r) => audit('server', payload.device && payload.device.id, 'enrollment_webhook', event, r.ok ? 'ok' : r.error))
      .catch(() => {});
  }
  const deviceInfo = (id) => {
    const d = db.prepare('SELECT device_id, name, computer_name, os, local_ip FROM devices WHERE device_id = ?').get(id) || { device_id: id };
    return { id: d.device_id, name: d.name || d.computer_name || d.device_id, os: d.os || '', ip: d.local_ip || '' };
  };

  // ---- Enrollment bookkeeping ----
  const setEnroll = (id, fields) => {
    db.prepare('INSERT INTO device_enrollment (device_id, enrolled_at) VALUES (?,?) ON CONFLICT(device_id) DO NOTHING').run(id, now());
    for (const k of ['invite_code', 'reenrolled', 'previous_groups', 'approved_by', 'approved_at', 'quarantine_reason', 'quarantined_at']) {
      if (Object.prototype.hasOwnProperty.call(fields, k)) db.prepare('UPDATE device_enrollment SET ' + k + ' = ? WHERE device_id = ?').run(fields[k], id);
    }
  };

  function quarantine(id, reason) {
    const gid = ensureGroup();
    const cur = db.prepare('SELECT group_id FROM device_group_map WHERE device_id = ?').all(id).map((r) => r.group_id);
    if (!cur.includes(gid)) setEnroll(id, { previous_groups: JSON.stringify(cur) });
    db.prepare('DELETE FROM device_group_map WHERE device_id = ? AND group_id <> ?').run(id, gid);
    baseAdd({ device_id: id, group_id: gid, _user: 'server' });
    setEnroll(id, { quarantine_reason: String(reason || '').slice(0, 200), quarantined_at: now() });
    cache.at = 0;
  }

  const byCode = (c) => db.prepare('SELECT * FROM invites WHERE code = ?').get(String(c || '').trim());
  const byToken = (t) => db.prepare('SELECT * FROM invites WHERE enrollment_token = ?').get(String(t || ''));
  const inviteProblem = (inv) => {
    if (!inv || inv.revoked) return 'Invalid invite code';
    if (inv.expires_at && Number(inv.expires_at) < now()) return 'This invite code has expired';
    if (inv.max_uses && Number(inv.uses) >= Number(inv.max_uses)) return 'This invite code has reached its limit';
    return null;
  };

  const baseValidate = deviceActions.validateInvite;
  deviceActions.validateInvite = (i) => {
    const r = baseValidate(i);
    if (!r || !r.success) return r;
    const why = inviteProblem(byCode(i.invite_code));
    return why ? { success: false, message: why, error: why } : r;
  };

  function afterEnroll(id, inv, existed) {
    const s = readSettings();
    db.prepare('UPDATE invites SET uses = uses + 1, last_used = ? WHERE code = ?').run(now(), inv.code);
    setEnroll(id, { invite_code: inv.code, reenrolled: existed ? 1 : 0 });
    const label = inv.label || inv.code.slice(0, 4) + '...';
    if (existed) {
      // The identity of a device that registers again with an invite cannot be trusted until a reviewer approves it.
      db.prepare('DELETE FROM device_secrets WHERE device_id = ?').run(id);
      if (s.quarantine) {
        quarantine(id, 'registered again with code "' + label + '"');
        audit('server', id, 'device_quarantined', 'registered again with invite "' + label + '", sent back to quarantine, stored password cleared', 'ok');
        notify('device.reenrolled', { device: deviceInfo(id), invite: { label }, text: 'Existing device ' + id + ' registered again and is waiting for approval' });
      } else {
        audit('server', id, 'device_reenrolled_open', 'registered again with invite "' + label + '", quarantine is off', 'ok');
      }
      return;
    }
    // A new device must not inherit anything left behind by an earlier device with the same ID.
    db.prepare('DELETE FROM device_group_map WHERE device_id = ?').run(id);
    db.prepare('DELETE FROM device_secrets WHERE device_id = ?').run(id);
    db.prepare('DELETE FROM device_policy WHERE device_id = ?').run(id);
    if (inv.skip_quarantine) {
      const g = inv.group_id && db.prepare('SELECT name FROM policy_groups WHERE id = ?').get(inv.group_id);
      if (g) baseAdd({ device_id: id, group_id: inv.group_id, _user: 'server' });
      audit('server', id, 'device_enrolled', 'invite "' + label + '" (no quarantine)' + (g ? ', group ' + g.name : ', no group'), 'ok');
      notify('device.enrolled', { device: deviceInfo(id), invite: { label }, text: 'New device ' + id + ' enrolled with "' + label + '"' });
    } else if (s.quarantine) {
      quarantine(id, 'new device, code "' + label + '"');
      audit('server', id, 'device_quarantined', 'new device enrolled with invite "' + label + '"', 'ok');
      notify('device.quarantined', { device: deviceInfo(id), invite: { label }, text: 'New device ' + id + ' is waiting for approval' });
    } else {
      audit('server', id, 'device_enrolled', 'invite "' + label + '", quarantine is off', 'ok');
    }
  }

  const baseRegister = deviceActions.registerDevice;
  deviceActions.registerDevice = (i) => {
    const id = String(i.device_id || '');
    const existing = id ? db.prepare('SELECT device_key FROM devices WHERE device_id = ?').get(id) : null;
    const keyOk = !!(existing && i.device_key && safeEq(i.device_key, existing.device_key));
    let inv = null;
    if (!keyOk) {
      inv = i.invite_code ? byCode(i.invite_code) : (i.enrollment_token ? byToken(i.enrollment_token) : null);
      if (inv && inv.revoked) inv = null;
      const why = inv ? inviteProblem(inv) : null;
      if (why) {
        audit('server', id, 'enroll_refused', why + ' (' + (inv.label || inv.code.slice(0, 4) + '...') + ')', 'denied');
        return { success: false, error: why };
      }
    }
    const res = baseRegister(i);
    if (!res || !res.success || keyOk || !inv) return res;
    try { afterEnroll(id, inv, !!existing); } catch (e) { console.error('enrollment', e.message); }
    return res;
  };

  // ---- Invite codes ----
  const statusOf = (r) => {
    if (r.revoked) return 'revoked';
    if (r.expires_at && Number(r.expires_at) < now()) return 'expired';
    if (r.max_uses && Number(r.uses) >= Number(r.max_uses)) return 'used up';
    return 'active';
  };
  const allowPermanent = () => process.env.ALLOW_PERMANENT_SKIP_CODES === 'true';
  const groupName = (id) => { const g = id && db.prepare('SELECT name FROM policy_groups WHERE id = ?').get(id); return g ? g.name : ''; };

  adminActions.createInvite = (i) => {
    const skip = isTrue(i.skip_quarantine);
    const label = str(i.label, 80);
    const hours = Number(i.expires_hours) > 0 ? Math.min(Number(i.expires_hours), 24 * 365) : 0;
    const maxUses = Math.floor(Number(i.max_uses)) > 0 ? Math.min(Math.floor(Number(i.max_uses)), 100000) : 0;
    let gid = null;
    if (skip) {
      if (!label) return fail('A code that skips quarantine needs a label, so you remember what it is for.');
      if (!hours && !maxUses && !allowPermanent()) {
        return fail('A code that skips quarantine needs an expiry time, a use limit, or both. Codes without either are off (set ALLOW_PERMANENT_SKIP_CODES=true on the server to allow them).');
      }
      if (!allowPermanent() && hours > 24 * 90) return fail('A code that skips quarantine can last at most 90 days.');
      if (i.group_id !== undefined && i.group_id !== null && i.group_id !== '') {
        gid = Number(i.group_id);
        if (!Number.isInteger(gid) || gid === groupId() || !db.prepare('SELECT 1 AS x FROM policy_groups WHERE id = ?').get(gid)) return fail('group not found');
      }
    }
    const code = rand(8).toUpperCase();
    const expires = hours ? now() + hours * HOUR : null;
    db.prepare(`INSERT INTO invites (code, account_id, account_name, enrollment_token, created_at, label, expires_at, max_uses, skip_quarantine, group_id, created_by)
      VALUES (?,?,?,?,?,?,?,?,?,?,?)`)
      .run(code, process.env.ACCOUNT_ID || 'acct-1', process.env.ACCOUNT_NAME || 'My Organization', rand(24), now(), label || null, expires, maxUses || null, skip ? 1 : 0, gid, String(i._user || ''));
    audit(i._user, '', 'create_invite', (label || '(no label)') + (skip ? ', skips quarantine' : ', quarantine') + (hours ? ', expires in ' + hours + ' h' : '') + (maxUses ? ', max ' + maxUses + ' devices' : '') + (gid ? ', group ' + groupName(gid) : ''), 'ok');
    return { success: true, invite_code: code, expires_at: expires, max_uses: maxUses || null };
  };

  adminActions.listInvites = () => {
    const rows = db.prepare(`SELECT i.*, (SELECT COUNT(*) FROM device_enrollment e WHERE e.invite_code = i.code) AS devices
      FROM invites i ORDER BY i.created_at DESC LIMIT 500`).all();
    const gid = groupId();
    const groups = db.prepare('SELECT id, name FROM policy_groups ORDER BY name').all().filter((g) => g.id !== gid);
    return {
      success: true, allow_permanent: allowPermanent(), groups,
      invites: rows.map((r) => ({
        code: r.code, label: r.label || '', skip_quarantine: !!r.skip_quarantine, group_id: r.group_id, group_name: groupName(r.group_id),
        created_at: r.created_at, created_by: r.created_by || '', expires_at: r.expires_at, max_uses: r.max_uses, uses: r.uses || 0,
        last_used: r.last_used, status: statusOf(r), devices: r.devices
      }))
    };
  };

  adminActions.listInviteDevices = (i) => {
    const inv = byCode(i.code);
    if (!inv) return { success: false, code: 'not_found' };
    const rows = db.prepare(`SELECT d.device_id, d.name, d.computer_name, e.enrolled_at FROM device_enrollment e
      JOIN devices d ON d.device_id = e.device_id WHERE e.invite_code = ? ORDER BY e.enrolled_at DESC LIMIT 500`).all(inv.code);
    const qid = groupId();
    return {
      success: true, label: inv.label || '',
      devices: rows.map((r) => ({
        device_id: r.device_id, name: r.name || r.computer_name || r.device_id, online: sockets.has(r.device_id),
        quarantined: isQuarantined(r.device_id), enrolled_at: r.enrolled_at,
        groups: db.prepare('SELECT g.name FROM device_group_map m JOIN policy_groups g ON g.id = m.group_id WHERE m.device_id = ? AND g.id <> ? ORDER BY g.name').all(r.device_id, qid).map((g) => g.name)
      }))
    };
  };

  adminActions.revokeInvite = (i) => {
    const inv = byCode(i.code);
    if (!inv) return { success: false, code: 'not_found' };
    db.prepare('UPDATE invites SET revoked = 1 WHERE code = ?').run(inv.code);
    let moved = 0;
    if (isTrue(i.quarantine_devices)) {
      for (const r of db.prepare('SELECT device_id FROM device_enrollment WHERE invite_code = ?').all(inv.code)) {
        if (isQuarantined(r.device_id)) continue;
        if (!db.prepare('SELECT 1 AS x FROM devices WHERE device_id = ?').get(r.device_id)) continue;
        quarantine(r.device_id, 'its code "' + (inv.label || inv.code.slice(0, 4) + '...') + '" was revoked by ' + (i._user || 'an admin'));
        moved++;
        audit(i._user, r.device_id, 'device_quarantined', 'its invite code was revoked', 'ok');
      }
    }
    audit(i._user, '', 'revoke_invite', (inv.label || inv.code.slice(0, 4) + '...') + (moved ? ', ' + moved + ' devices sent to quarantine' : ''), 'ok');
    notify('invite.revoked', { invite: { label: inv.label || '' }, text: 'Invite code "' + (inv.label || inv.code.slice(0, 4) + '...') + '" was revoked by ' + (i._user || 'an admin') + (moved ? ' (' + moved + ' devices quarantined)' : '') });
    return { success: true, quarantined: moved };
  };

  // ---- New devices (visible to global admins and the named reviewers only) ----
  adminActions.getEnrollmentStatus = (i) => {
    const a = i._admin;
    if (!a || !a.reviewer) return { success: true, reviewer: false, waiting: 0 };
    return { success: true, reviewer: true, waiting: state().set.size };
  };

  adminActions.listQuarantined = (i) => {
    const a = i._admin;
    if (!a || !a.reviewer) return fail('only global admins and the named reviewers can see new devices', { code: 'forbidden' });
    const gid = groupId();
    const rows = db.prepare(`SELECT d.device_id, d.name, d.computer_name, d.os, d.local_ip, d.created_at, d.last_seen,
        e.invite_code, e.enrolled_at, e.reenrolled, e.previous_groups, e.quarantine_reason, e.quarantined_at, i.label AS invite_label
      FROM device_group_map m JOIN devices d ON d.device_id = m.device_id
      LEFT JOIN device_enrollment e ON e.device_id = d.device_id LEFT JOIN invites i ON i.code = e.invite_code
      WHERE m.group_id = ? ORDER BY d.created_at DESC`).all(gid);
    const groups = db.prepare('SELECT id, name FROM policy_groups ORDER BY name').all()
      .filter((g) => g.id !== gid && (a.scope.all || a.scope.groups.has(g.id)));
    return {
      success: true, quarantine_enabled: state().s.quarantine, groups,
      devices: rows.map((r) => {
        const prev = (parse(r.previous_groups) || []).map((g) => ({ id: g, name: groupName(g) })).filter((g) => g.name && (a.scope.all || a.scope.groups.has(g.id)));
        return {
          device_id: r.device_id, name: r.name || r.computer_name || r.device_id, computer_name: r.computer_name, os: r.os, local_ip: r.local_ip,
          online: sockets.has(r.device_id), last_seen: r.last_seen, enrolled_at: r.enrolled_at || r.created_at,
          reenrolled: !!r.reenrolled, invite_label: r.invite_label || (r.invite_code ? r.invite_code.slice(0, 4) + '...' : ''), previous_groups: prev, reason: r.quarantine_reason || '', quarantined_at: r.quarantined_at || null
        };
      })
    };
  };

  adminActions.approveDevices = (i) => {
    const a = i._admin;
    if (!a || !a.reviewer) return fail('only global admins and the named reviewers can approve new devices', { code: 'forbidden' });
    const ids = [...new Set((Array.isArray(i.device_ids) ? i.device_ids : (i.device_id ? [i.device_id] : [])).map(String))];
    if (!ids.length || ids.length > 200) return fail('select between 1 and 200 devices');
    const qid = groupId();
    const notIn = ids.filter((x) => !isQuarantined(x));
    if (notIn.length) return fail('these devices are not in quarantine: ' + notIn.slice(0, 5).join(', '));
    const groupOk = (g) => a.scope.all || a.scope.groups.has(Number(g));
    const ungroupedOk = a.scope.all || a.scope.ungrouped;
    const restore = isTrue(i.restore_previous);
    let fixed = [];
    if (!restore) {
      if (i.group_id === null || i.group_id === undefined || i.group_id === '') {
        if (!ungroupedOk) return fail('you cannot leave devices without a group');
      } else {
        const g = Number(i.group_id);
        if (!Number.isInteger(g) || g === qid || !db.prepare('SELECT 1 AS x FROM policy_groups WHERE id = ?').get(g)) return fail('group not found');
        if (!groupOk(g)) return fail('that group is outside your scope');
        fixed = [g];
      }
    }
    const failed = [];
    let approved = 0;
    for (const id of ids) {
      let to = fixed;
      if (restore) {
        const rec = db.prepare('SELECT previous_groups FROM device_enrollment WHERE device_id = ?').get(id);
        to = (parse(rec && rec.previous_groups) || []).filter((g) => g !== qid && db.prepare('SELECT 1 AS x FROM policy_groups WHERE id = ?').get(g));
        if (!to.every(groupOk) || (!to.length && !ungroupedOk)) { failed.push({ device_id: id, error: 'its earlier groups are outside your scope' }); continue; }
      }
      baseRemove({ device_id: id, group_id: qid, _user: i._user });
      for (const g of to) baseAdd({ device_id: id, group_id: g, _user: i._user });
      setEnroll(id, { approved_by: String(i._user || ''), approved_at: now() });
      audit(i._user, id, 'device_approved', to.length ? 'moved to ' + to.map(groupName).join(', ') : 'released without a group', 'ok');
      approved++;
    }
    cache.at = 0;
    return { success: failed.length === 0, approved, failed };
  };

  // The quarantine group is entered and left only through "Send to quarantine" and Approve, so the plain group actions refuse it.
  const MSG_GROUP = 'the quarantine group cannot be assigned here. Use "Send to quarantine" in the Actions menu.';
  const MSG_DEVICE = 'that device is in quarantine. Approve it from the New devices page first.';
  const groupGuard = (i) => {
    const qid = groupId();
    const gids = [i.group_id, ...(Array.isArray(i.group_ids) ? i.group_ids : [])].filter((v) => v !== undefined && v !== null && v !== '');
    if (gids.some((g) => Number(g) === qid)) return MSG_GROUP;
    const ids = [i.device_id, ...(Array.isArray(i.device_ids) ? i.device_ids : [])].filter((v) => v !== undefined && v !== null && v !== '');
    if (ids.some((d) => isQuarantined(d))) return MSG_DEVICE;
    return null;
  };
  for (const name of ['addDeviceToGroup', 'removeDeviceFromGroup', 'setDeviceGroup', 'addDevicesToGroup', 'removeDevicesFromGroup']) {
    const orig = adminActions[name];
    if (typeof orig !== 'function') continue;
    adminActions[name] = (i) => {
      const why = groupGuard(i);
      return why ? fail(why, { code: 'quarantine_group' }) : orig(i);
    };
  }

  const baseListGroups = adminActions.listGroups;
  if (typeof baseListGroups === 'function') {
    adminActions.listGroups = async (i) => {
      const r = await baseListGroups(i);
      if (r && r.success && Array.isArray(r.groups)) {
        const q = groupId();
        r.groups = r.groups.map((g) => (g.id === q ? Object.assign({}, g, { quarantine: true }) : g));
      }
      return r;
    };
  }

  adminActions.quarantineDevices = (i) => {
    const a = i._admin;
    if (!a || !a.reviewer) return fail('only global admins and the named reviewers can send devices to quarantine', { code: 'forbidden' });
    const ids = [...new Set((Array.isArray(i.device_ids) ? i.device_ids : (i.device_id ? [i.device_id] : [])).map(String))];
    if (!ids.length || ids.length > 200) return fail('select between 1 and 200 devices');
    const inScope = (id) => {
      if (a.scope.all) return true;
      const gs = db.prepare('SELECT group_id FROM device_group_map WHERE device_id = ?').all(id).map((r) => r.group_id);
      return gs.length === 0 ? a.scope.ungrouped : gs.some((g) => a.scope.groups.has(g));
    };
    for (const id of ids) {
      if (!db.prepare('SELECT 1 AS x FROM devices WHERE device_id = ?').get(id)) return fail('unknown device ' + id);
      if (!isQuarantined(id) && !inScope(id)) return fail('device ' + id + ' is outside your scope');
    }
    let moved = 0;
    let already = 0;
    for (const id of ids) {
      if (isQuarantined(id)) { already++; continue; }
      quarantine(id, 'sent to quarantine by ' + (i._user || 'an admin'));
      moved++;
      audit(i._user, id, 'device_quarantined', 'sent to quarantine by ' + (i._user || 'an admin'), 'ok');
      notify('device.quarantined', { device: deviceInfo(id), invite: { label: '' }, text: 'Device ' + id + ' was sent to quarantine by ' + (i._user || 'an admin') });
    }
    return { success: true, quarantined: moved, already };
  };

  const baseGroupDelete = baseDeleteGroup;
  adminActions.deleteGroup = (i) => {
    if (baseGroupDelete && Number(i.id) === groupId() && (state().s.quarantine || state().set.size > 0)) {
      return fail('this is the quarantine group for new devices. Turn quarantine off and approve or remove its devices first.');
    }
    return baseGroupDelete(i);
  };

  // ---- Settings page ----
  adminActions.getEnrollmentSettings = () => {
    const s = readSettings();
    const w = Object.assign({}, s.webhook, { has_secret: !!s.webhook.secret });
    delete w.secret;
    const admins = db.prepare(`SELECT a.display_name AS name, (r.kind = 'global') AS is_global FROM admins a JOIN roles r ON r.id = a.role_id WHERE a.active = 1 ORDER BY a.display_name`).all();
    return {
      success: true, quarantine: s.quarantine, reviewers: s.reviewers, webhook: w, events: EVENTS,
      group: { id: s.group_id, name: groupName(s.group_id) }, allow_permanent: allowPermanent(),
      admins: admins.map((x) => ({ name: x.name, global: !!x.is_global }))
    };
  };

  adminActions.saveEnrollmentSettings = (i) => {
    const cur = readSettings();
    const w = i.webhook && typeof i.webhook === 'object' ? i.webhook : {};
    const url = w.url === undefined ? cur.webhook.url : str(w.url, 500);
    if (url && !/^https?:\/\//i.test(url)) return fail('webhook URL must start with http:// or https://');
    let reviewers = cur.reviewers;
    if (i.reviewers !== undefined) {
      if (!Array.isArray(i.reviewers)) return fail('reviewers must be a list of admin names');
      const known = new Map(db.prepare(`SELECT a.display_name AS name, (r.kind = 'global') AS is_global FROM admins a JOIN roles r ON r.id = a.role_id WHERE a.active = 1`).all().map((x) => [x.name.toLowerCase(), x]));
      reviewers = [];
      for (const n of i.reviewers.map(String)) {
        const k = known.get(n.toLowerCase());
        if (!k) return fail('no active admin is called ' + n);
        if (!k.is_global && !reviewers.includes(k.name)) reviewers.push(k.name);
      }
    }
    const next = {
      quarantine: i.quarantine === undefined ? cur.quarantine : isTrue(i.quarantine),
      group_id: cur.group_id,
      reviewers,
      webhook: {
        enabled: w.enabled === undefined ? cur.webhook.enabled : isTrue(w.enabled),
        url,
        secret: isTrue(w.clear_secret) ? '' : (w.secret ? str(w.secret, 200) : cur.webhook.secret),
        format: w.format === 'slack' ? 'slack' : (w.format === 'json' ? 'json' : cur.webhook.format),
        events: Array.isArray(w.events) ? w.events.filter((e) => EVENTS.includes(e)) : cur.webhook.events
      }
    };
    writeSettings(next);
    audit(i._user, '', 'save_enrollment_settings', 'quarantine ' + (next.quarantine ? 'on' : 'off') + ', reviewers: ' + (next.reviewers.join(', ') || '(none)') + ', webhook ' + (next.webhook.enabled ? 'on' : 'off'), 'ok');
    return { success: true };
  };

  adminActions.testEnrollmentWebhook = async () => {
    const w = readSettings().webhook;
    if (!w.url) return fail('webhook URL is not set');
    const r = await deliver(w, 'device.test', { device: { id: 'test', name: 'Test device', os: '', ip: '' }, invite: { label: 'test' }, text: 'This is a test from the dashboard' }, 1);
    return r.ok ? { success: true, status: r.status } : fail(r.error);
  };

  return { isQuarantined, anyQuarantined, groupId, isReviewer };
};
