'use strict';
const crypto = require('crypto');

const SCHEMA = [
  { key: 'file_transfer', type: 'deny', label: 'File transfer' },
  { key: 'clipboard', type: 'deny', label: 'Clipboard' },
  { key: 'keyboard', type: 'deny', label: 'Keyboard and mouse' },
  { key: 'audio', type: 'deny', label: 'Audio' },
  { key: 'remote_printing', type: 'deny', label: 'Remote printing' },
  { key: 'terminal', type: 'deny', label: 'Remote terminal' },
  { key: 'tunnel', type: 'deny', label: 'TCP tunneling' },
  { key: 'kvm', type: 'deny', label: 'KVM mode' },
  { key: 'sensor_reads', type: 'deny', label: 'Hardware and sensor reads' },
  { key: 'usb_devices', type: 'deny', label: 'USB devices' },
  { key: 'recording', type: 'force', label: 'Force session recording' },
  { key: 'require_approval', type: 'force', label: 'Require approval click' },
  { key: 'direct_connections', type: 'force', label: 'Force direct connections' },
  { key: 'remote_printing_on', type: 'force', label: 'Force remote printing on' },
  { key: 'skip_approval_file_transfer', type: 'force', label: 'Skip approval for file transfer' },
  { key: 'skip_approval_terminal', type: 'force', label: 'Skip approval for terminal' },
  { key: 'settings_admin_only', type: 'force', label: 'Settings for administrators only' },
  { key: 'keep_screen_on', type: 'force', label: 'Keep screen on' },
  { key: 'lock_after_session', type: 'force', label: 'Lock after session' },
  { key: 'approval_countdown', type: 'int', max: 300, label: 'Approval countdown (seconds)' },
  { key: 'recording_retention_days', type: 'int', max: 3650, label: 'Recording retention (days)' },
  { key: 'session_timeout', type: 'int', max: 1000000, label: 'Session timeout' }
];
const BY_KEY = new Map(SCHEMA.map((s) => [s.key, s]));
const LINK_SAFE = /^[A-Za-z0-9_.~-]{1,64}$/;
const ALPHABET = 'ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789';
const isTrue = (v) => v === true || v === 'true';
const genPassword = () => Array.from({ length: 16 }, () => ALPHABET[crypto.randomInt(ALPHABET.length)]).join('');

function normalize(raw) {
  const policy = {};
  const errors = [];
  for (const [k, v] of Object.entries(raw || {})) {
    const item = BY_KEY.get(k);
    if (!item) {
      if (k === 'session_rights_strictest' && v && typeof v === 'object') policy[k] = v;
      else errors.push('unknown policy key: ' + k);
      continue;
    }
    if (item.type === 'int') {
      const n = Number(v);
      if (Number.isInteger(n) && n >= 0 && n <= item.max) policy[k] = n;
      else errors.push(k + ' must be an integer from 0 to ' + item.max);
    } else if (typeof v === 'boolean') {
      policy[k] = v;
    } else if (v === 'true' || v === 'false') {
      policy[k] = v === 'true';
    } else {
      errors.push(k + ' must be true or false');
    }
  }
  return { policy, errors };
}

const normalizeLocked = (list) => (Array.isArray(list)
  ? [...new Set(list.map(String).filter((k) => BY_KEY.has(k) || k === 'session_rights_strictest'))]
  : []);

module.exports = function install({ db, nsp, adminActions, parse, now }) {
  db.exec(`
    CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS policy_groups (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL UNIQUE, policy TEXT NOT NULL DEFAULT '{}');
    CREATE TABLE IF NOT EXISTS device_group_map (device_id TEXT NOT NULL, group_id INTEGER NOT NULL, PRIMARY KEY (device_id, group_id));
    CREATE TABLE IF NOT EXISTS device_policy (device_id TEXT PRIMARY KEY, policy TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS device_secrets (device_id TEXT PRIMARY KEY, password_enc TEXT NOT NULL, status TEXT NOT NULL, updated_at INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS audit (
      id INTEGER PRIMARY KEY AUTOINCREMENT, at INTEGER NOT NULL, user TEXT, device_id TEXT,
      action TEXT, detail TEXT, result TEXT
    );
  `);

  // A device can be in several groups. Older databases allowed one group per device: convert them once.
  {
    const pkCols = db.prepare('PRAGMA table_info(device_group_map)').all().filter((c) => c.pk > 0);
    if (pkCols.length === 1) {
      try {
        db.exec(`BEGIN;
          ALTER TABLE device_group_map RENAME TO device_group_map_old;
          CREATE TABLE device_group_map (device_id TEXT NOT NULL, group_id INTEGER NOT NULL, PRIMARY KEY (device_id, group_id));
          INSERT OR IGNORE INTO device_group_map (device_id, group_id) SELECT device_id, group_id FROM device_group_map_old;
          DROP TABLE device_group_map_old;
          COMMIT;`);
        console.log('[groups] devices can now belong to several groups (existing assignments kept)');
      } catch (e) {
        try { db.exec('ROLLBACK'); } catch (x) { /* nothing was open */ }
        throw e;
      }
    }
  }

  const audit = (user, deviceId, action, detail, result) => {
    db.prepare('INSERT INTO audit (at, user, device_id, action, detail, result) VALUES (?,?,?,?,?,?)')
      .run(now(), String(user || ''), String(deviceId || ''), action, String(detail || '').slice(0, 500), String(result || ''));
  };
  const deviceExists = (id) => !!db.prepare('SELECT 1 AS x FROM devices WHERE device_id = ?').get(id);
  const asObject = (v) => {
    const raw = typeof v === 'string' ? parse(v) : v;
    return raw && typeof raw === 'object' && !Array.isArray(raw) ? raw : null;
  };

  // Sends to every socket of the device (the app and the Windows service both register).
  const sendAll = (id, event, data) => {
    let n = 0;
    for (const s of nsp.sockets.values()) {
      if (s.data && s.data.deviceId === id) { s.emit(event, data); n++; }
    }
    return n > 0;
  };

  const getJson = (key, dflt) => {
    const r = db.prepare('SELECT value FROM settings WHERE key = ?').get(key);
    return r ? (parse(r.value) || dflt) : dflt;
  };
  const setJson = (key, val) => db.prepare('INSERT INTO settings (key, value) VALUES (?,?) ON CONFLICT(key) DO UPDATE SET value = excluded.value')
    .run(key, JSON.stringify(val));
  const getGlobal = () => Object.assign({ policy: {}, allow_group_override: true, locked_keys: [] }, getJson('global_policy', {}));

  // Several groups: the stricter setting wins. A deny or force switch is on if any group turns it on.
  // Numbers: the longest approval countdown and retention, the shortest non-zero session timeout.
  function mergeGroups(list) {
    const out = {};
    for (const p of list) {
      for (const [k, v] of Object.entries(p)) {
        const item = BY_KEY.get(k);
        if (!item) {
          if (!(k in out)) out[k] = v;
        } else if (item.type === 'int') {
          if (!(k in out)) out[k] = v;
          else if (k === 'session_timeout') out[k] = out[k] === 0 ? v : (v === 0 ? out[k] : Math.min(out[k], v));
          else out[k] = Math.max(out[k], v);
        } else {
          out[k] = out[k] === true || v === true;
        }
      }
    }
    return out;
  }

  const groupsOfDevice = (id) => db.prepare(`SELECT g.id AS id, g.name AS name, g.policy AS policy
    FROM device_group_map m JOIN policy_groups g ON g.id = m.group_id WHERE m.device_id = ? ORDER BY g.name`).all(id);

  function layers(id) {
    const grp = groupsOfDevice(id);
    const dev = db.prepare('SELECT policy FROM device_policy WHERE device_id = ?').get(id);
    return {
      global: getGlobal(),
      group: mergeGroups(grp.map((g) => parse(g.policy) || {})),
      groups: grp.map((g) => ({ id: g.id, name: g.name })),
      device: dev ? (parse(dev.policy) || {}) : {}
    };
  }

  function effective(id) {
    const { global: g, group, device } = layers(id);
    const locked = new Set(g.locked_keys || []);
    if (g.allow_group_override === false) for (const k of Object.keys(g.policy)) locked.add(k);
    const out = Object.assign({}, g.policy);
    for (const layer of [group, device]) {
      for (const [k, v] of Object.entries(layer)) if (!locked.has(k)) out[k] = v;
    }
    return out;
  }

  function apply(id) {
    const eff = effective(id);
    db.prepare('UPDATE devices SET policy = ? WHERE device_id = ?').run(JSON.stringify(eff), id);
    return sendAll(id, 'settings:device_policy', eff);
  }
  const applyMany = (ids) => ids.reduce((n, id) => n + (apply(id) ? 1 : 0), 0);
  const allIds = () => db.prepare('SELECT device_id FROM devices').all().map((r) => r.device_id);
  const groupMembers = (gid) => db.prepare('SELECT device_id FROM device_group_map WHERE group_id = ?').all(gid).map((r) => r.device_id);

  adminActions.getPolicySchema = () => ({ success: true, schema: SCHEMA });
  adminActions.getGlobalPolicy = () => ({ success: true, global: getGlobal() });

  adminActions.setGlobalPolicy = (i) => {
    const cur = getGlobal();
    const raw = i.policy === undefined ? cur.policy : asObject(i.policy);
    if (!raw) return { success: false, error: 'policy must be an object' };
    const { policy, errors } = normalize(raw);
    if (errors.length) return { success: false, error: errors.join('; ') };
    const next = {
      policy,
      allow_group_override: i.allow_group_override === undefined ? cur.allow_group_override !== false : isTrue(i.allow_group_override),
      locked_keys: i.locked_keys === undefined ? cur.locked_keys : normalizeLocked(i.locked_keys)
    };
    setJson('global_policy', next);
    audit(i._user, '', 'set_global_policy', JSON.stringify(next), 'ok');
    return { success: true, global: next, applied: applyMany(allIds()) };
  };

  adminActions.listGroups = () => {
    const rows = db.prepare(`SELECT g.id, g.name, g.policy,
      (SELECT COUNT(*) FROM device_group_map m WHERE m.group_id = g.id) AS devices
      FROM policy_groups g ORDER BY g.name`).all();
    return { success: true, groups: rows.map((r) => ({ id: r.id, name: r.name, policy: parse(r.policy) || {}, devices: r.devices })) };
  };

  adminActions.saveGroup = (i) => {
    const name = String(i.name || '').trim();
    if (!name || name.length > 60) return { success: false, error: 'name is required (60 characters at most)' };
    const raw = i.policy === undefined ? {} : asObject(i.policy);
    if (!raw) return { success: false, error: 'policy must be an object' };
    const { policy, errors } = normalize(raw);
    if (errors.length) return { success: false, error: errors.join('; ') };
    let id = i.id === undefined || i.id === null || i.id === '' ? null : Number(i.id);
    try {
      if (id) {
        if (!db.prepare('SELECT 1 AS x FROM policy_groups WHERE id = ?').get(id)) return { success: false, code: 'not_found' };
        db.prepare('UPDATE policy_groups SET name = ?, policy = ? WHERE id = ?').run(name, JSON.stringify(policy), id);
      } else {
        id = Number(db.prepare('INSERT INTO policy_groups (name, policy) VALUES (?,?)').run(name, JSON.stringify(policy)).lastInsertRowid);
      }
    } catch (e) {
      return { success: false, error: 'a group with that name already exists' };
    }
    audit(i._user, '', 'save_group', name + ' ' + JSON.stringify(policy), 'ok');
    return { success: true, id, applied: applyMany(groupMembers(id)) };
  };

  adminActions.deleteGroup = (i) => {
    const id = Number(i.id);
    const members = groupMembers(id);
    db.prepare('DELETE FROM device_group_map WHERE group_id = ?').run(id);
    db.prepare('DELETE FROM policy_groups WHERE id = ?').run(id);
    audit(i._user, '', 'delete_group', String(id), 'ok');
    return { success: true, applied: applyMany(members) };
  };

  const groupExists = (gid) => Number.isInteger(gid) && !!db.prepare('SELECT 1 AS x FROM policy_groups WHERE id = ?').get(gid);
  const groupList = (id) => groupsOfDevice(id).map((g) => ({ id: g.id, name: g.name }));
  const respond = (id) => ({ success: true, delivered: apply(id), effective: effective(id), groups: groupList(id) });
  // Unrestricted admins may change every membership; restricted admins only memberships in their own groups.
  const mayTouch = (i, gid) => !i._admin || i._admin.scope.all || i._admin.scope.groups.has(Number(gid));
  const manyIds = (i) => (Array.isArray(i.device_ids) ? [...new Set(i.device_ids.map(String))].filter(deviceExists) : []);

  adminActions.addDeviceToGroup = (i) => {
    const id = String(i.device_id || '');
    const gid = Number(i.group_id);
    if (!deviceExists(id)) return { success: false, code: 'not_found' };
    if (!groupExists(gid)) return { success: false, error: 'group not found' };
    db.prepare('INSERT OR IGNORE INTO device_group_map (device_id, group_id) VALUES (?,?)').run(id, gid);
    audit(i._user, id, 'add_device_group', String(gid), 'ok');
    return respond(id);
  };

  adminActions.removeDeviceFromGroup = (i) => {
    const id = String(i.device_id || '');
    const gid = Number(i.group_id);
    if (!deviceExists(id)) return { success: false, code: 'not_found' };
    db.prepare('DELETE FROM device_group_map WHERE device_id = ? AND group_id = ?').run(id, gid);
    audit(i._user, id, 'remove_device_group', String(gid), 'ok');
    return respond(id);
  };

  adminActions.addDevicesToGroup = (i) => {
    const gid = Number(i.group_id);
    if (!groupExists(gid)) return { success: false, error: 'group not found' };
    const ids = manyIds(i);
    for (const id of ids) db.prepare('INSERT OR IGNORE INTO device_group_map (device_id, group_id) VALUES (?,?)').run(id, gid);
    audit(i._user, '', 'add_devices_group', ids.length + ' devices to group ' + gid, 'ok');
    return { success: true, changed: ids.length, applied: applyMany(ids) };
  };

  adminActions.removeDevicesFromGroup = (i) => {
    const gid = Number(i.group_id);
    const ids = manyIds(i);
    for (const id of ids) db.prepare('DELETE FROM device_group_map WHERE device_id = ? AND group_id = ?').run(id, gid);
    audit(i._user, '', 'remove_devices_group', ids.length + ' devices from group ' + gid, 'ok');
    return { success: true, changed: ids.length, applied: applyMany(ids) };
  };

  // Older single-group call: replaces the memberships the caller may change with one group, or clears them.
  adminActions.setDeviceGroup = (i) => {
    const id = String(i.device_id || '');
    if (!deviceExists(id)) return { success: false, code: 'not_found' };
    let gid = null;
    if (!(i.group_id === null || i.group_id === undefined || i.group_id === '')) {
      gid = Number(i.group_id);
      if (!groupExists(gid)) return { success: false, error: 'group not found' };
    }
    for (const r of db.prepare('SELECT group_id FROM device_group_map WHERE device_id = ?').all(id)) {
      if (r.group_id !== gid && mayTouch(i, r.group_id)) db.prepare('DELETE FROM device_group_map WHERE device_id = ? AND group_id = ?').run(id, r.group_id);
    }
    if (gid !== null) db.prepare('INSERT OR IGNORE INTO device_group_map (device_id, group_id) VALUES (?,?)').run(id, gid);
    audit(i._user, id, 'set_device_group', String(i.group_id), 'ok');
    return respond(id);
  };

  // Per-device override layer. An empty policy clears the override.
  adminActions.setPolicy = (i) => {
    const id = String(i.device_id || '');
    if (!id) return { success: false, error: 'device_id required (use setGlobalPolicy for all devices)' };
    if (!deviceExists(id)) return { success: false, code: 'not_found' };
    const raw = asObject(i.policy);
    if (!raw) return { success: false, error: 'policy object required' };
    const { policy, errors } = normalize(raw);
    if (errors.length) return { success: false, error: errors.join('; ') };
    if (Object.keys(policy).length === 0) db.prepare('DELETE FROM device_policy WHERE device_id = ?').run(id);
    else db.prepare('INSERT INTO device_policy (device_id, policy) VALUES (?,?) ON CONFLICT(device_id) DO UPDATE SET policy = excluded.policy').run(id, JSON.stringify(policy));
    audit(i._user, id, 'set_device_policy', JSON.stringify(policy), 'ok');
    return { success: true, delivered: apply(id), effective: effective(id) };
  };

  adminActions.getEffectivePolicy = (i) => {
    const id = String(i.device_id || '');
    if (!deviceExists(id)) return { success: false, code: 'not_found' };
    return Object.assign({ success: true, effective: effective(id) }, layers(id));
  };

  const baseGetDevices = adminActions.getDevices;
  adminActions.getDevices = async (i) => {
    const r = await baseGetDevices(i);
    if (!r.success) return r;
    const gm = new Map();
    for (const x of db.prepare('SELECT m.device_id AS device_id, g.id AS id, g.name AS name FROM device_group_map m JOIN policy_groups g ON g.id = m.group_id ORDER BY g.name').all()) {
      if (!gm.has(x.device_id)) gm.set(x.device_id, []);
      gm.get(x.device_id).push({ id: x.id, name: x.name });
    }
    const pw = new Map(db.prepare('SELECT device_id, status FROM device_secrets').all().map((x) => [x.device_id, x.status]));
    for (const d of r.devices) {
      const gs = gm.get(d.device_id) || [];
      d.groups = gs;
      d.group_id = gs.length ? gs[0].id : null;
      d.group_name = gs.length ? gs.map((g) => g.name).join(', ') : null;
      d.password_status = pw.get(d.device_id) || null;
    }
    return r;
  };

  // Stored connection passwords: AES-256-GCM with SECRET_KEY (64 hex characters).
  const keyBuf = () => {
    const k = process.env.SECRET_KEY || '';
    return /^[0-9a-fA-F]{64}$/.test(k) ? Buffer.from(k, 'hex') : null;
  };
  const enc = (plain) => {
    const iv = crypto.randomBytes(12);
    const c = crypto.createCipheriv('aes-256-gcm', keyBuf(), iv);
    const ct = Buffer.concat([c.update(plain, 'utf8'), c.final()]);
    return Buffer.concat([iv, c.getAuthTag(), ct]).toString('base64');
  };
  const dec = (b64) => {
    const b = Buffer.from(b64, 'base64');
    const d = crypto.createDecipheriv('aes-256-gcm', keyBuf(), b.subarray(0, 12));
    d.setAuthTag(b.subarray(12, 28));
    return Buffer.concat([d.update(b.subarray(28)), d.final()]).toString('utf8');
  };
  const storePassword = (id, pw, status) => db.prepare(`INSERT INTO device_secrets (device_id, password_enc, status, updated_at) VALUES (?,?,?,?)
    ON CONFLICT(device_id) DO UPDATE SET password_enc = excluded.password_enc, status = excluded.status, updated_at = excluded.updated_at`)
    .run(id, enc(pw), status, now());
  const readPassword = (id) => {
    if (!keyBuf()) return null;
    const r = db.prepare('SELECT password_enc FROM device_secrets WHERE device_id = ?').get(id);
    if (!r) return null;
    try { return dec(r.password_enc); } catch (e) { return null; }
  };
  const pendingChanges = new Map();

  adminActions.getServerInfo = () => ({ success: true, secrets_enabled: !!keyBuf() });

  adminActions.savePassword = (i) => {
    const id = String(i.device_id || '');
    const pw = String(i.password || '');
    if (!deviceExists(id)) return { success: false, code: 'not_found' };
    if (!pw || pw.length > 128) return { success: false, error: 'password required' };
    if (!keyBuf()) return { success: false, error: 'SECRET_KEY is not set, so passwords cannot be stored' };
    storePassword(id, pw, 'ok');
    audit(i._user, id, 'save_password', 'stored the device password', 'ok');
    return { success: true, link_safe: LINK_SAFE.test(pw) };
  };

  adminActions.clearPassword = (i) => {
    const id = String(i.device_id || '');
    db.prepare('DELETE FROM device_secrets WHERE device_id = ?').run(id);
    audit(i._user, id, 'clear_password', '', 'ok');
    return { success: true };
  };

  adminActions.setPassword = (i) => {
    const id = String(i.device_id || '');
    if (!deviceExists(id)) return { success: false, code: 'not_found' };
    let pw = i.password ? String(i.password) : '';
    let generated = false;
    if (!pw || isTrue(i.generate)) { pw = genPassword(); generated = true; }
    if (pw.length < 8 || !LINK_SAFE.test(pw)) {
      return { success: false, error: 'password must be 8 to 64 characters: letters, digits and _ . ~ - only' };
    }
    const save = i.save === undefined ? true : isTrue(i.save);
    if (save && !keyBuf()) return { success: false, error: 'SECRET_KEY is not set, so the password cannot be stored (send save=false to push without storing)' };
    const change_id = crypto.randomBytes(8).toString('hex');
    if (!sendAll(id, 'settings:password', { change_id, password: pw })) return { success: false, code: 'offline' };
    if (save) { storePassword(id, pw, 'pending'); pendingChanges.set(change_id, id); }
    audit(i._user, id, 'set_password', 'change_id ' + change_id, save ? 'pending' : 'sent');
    const out = { success: true, change_id, saved: save };
    if (generated) out.password = pw;
    return out;
  };

  adminActions.getConnectionLink = (i) => {
    const id = String(i.device_id || '');
    if (!/^[0-9A-Za-z_.@-]{1,40}$/.test(id)) return { success: false, error: 'invalid device id' };
    const type = i.type === 'filetransfer' ? 'filetransfer' : 'connect';
    let url = 'hoptodesk://' + type + '/' + encodeURIComponent(id);
    let withPassword = false;
    if (type === 'connect') {
      const pw = readPassword(id);
      if (pw && LINK_SAFE.test(pw)) { url += '/' + pw; withPassword = true; }
    }
    audit(i._user, id, 'connection_link', type + (withPassword ? ' with stored password' : ''), 'ok');
    if (type === 'filetransfer' && isTrue(i.copy_password)) {
      const fp = readPassword(id);
      if (fp) {
        audit(i._user, id, 'copy_password', 'stored password handed over for the Files clipboard copy', 'ok');
        return { success: true, url, with_password: false, password: fp };
      }
    }
    return { success: true, url, with_password: withPassword };
  };

  nsp.on('connection', (socket) => {
    socket.on('register', () => {
      const id = socket.data && socket.data.deviceId;
      if (!id) return;
      const eff = effective(id);
      db.prepare('UPDATE devices SET policy = ? WHERE device_id = ?').run(JSON.stringify(eff), id);
      socket.emit('settings:device_policy', eff);
    });

    socket.on('settings:password_result', (d) => {
      const cid = d && d.change_id;
      const id = cid && pendingChanges.get(cid);
      audit('device', id || (socket.data && socket.data.deviceId), 'password_result', JSON.stringify(d || {}), '');
      if (!id) return;
      pendingChanges.delete(cid);
      const failed = d.success === false || d.ok === false || !!d.error;
      if (failed) db.prepare('DELETE FROM device_secrets WHERE device_id = ?').run(id);
      else db.prepare(`UPDATE device_secrets SET status = 'ok' WHERE device_id = ?`).run(id);
    });
  });
};
