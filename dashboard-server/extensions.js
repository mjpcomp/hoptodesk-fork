'use strict';

const BOOL_KEYS = [
  'file_transfer', 'clipboard', 'keyboard', 'audio', 'remote_printing', 'terminal', 'tunnel', 'kvm',
  'sensor_reads', 'usb_devices', 'recording', 'require_approval', 'direct_connections',
  'remote_printing_on', 'skip_approval_file_transfer', 'skip_approval_terminal',
  'settings_admin_only', 'keep_screen_on', 'lock_after_session'
];
const INT_KEYS = { approval_countdown: 300, recording_retention_days: 3650, session_timeout: 1000000 };
const has = (o, k) => Object.prototype.hasOwnProperty.call(o, k);

function normalizePolicy(raw) {
  const policy = {};
  const errors = [];
  for (const [k, v] of Object.entries(raw || {})) {
    if (BOOL_KEYS.includes(k)) {
      if (typeof v === 'boolean') policy[k] = v;
      else if (v === 'true' || v === 'false') policy[k] = v === 'true';
      else errors.push(k + ' must be true or false');
    } else if (has(INT_KEYS, k)) {
      const n = Number(v);
      if (Number.isInteger(n) && n >= 0 && n <= INT_KEYS[k]) policy[k] = n;
      else errors.push(k + ' must be an integer from 0 to ' + INT_KEYS[k]);
    } else if (k === 'session_rights_strictest' && v && typeof v === 'object') {
      policy[k] = v;
    } else {
      errors.push('unknown policy key: ' + k);
    }
  }
  return { policy, errors };
}

module.exports = function install({ db, nsp, sockets, sendTo, adminActions, parse, now }) {
  db.exec(`CREATE TABLE IF NOT EXISTS sessions (
    id INTEGER PRIMARY KEY AUTOINCREMENT, device_id TEXT NOT NULL, started_at INTEGER NOT NULL,
    ended_at INTEGER, session_type TEXT, remote_ip TEXT, peer_name TEXT, issue TEXT, reason TEXT
  )`);

  const targets = (i) => {
    if (i.device_id) return [String(i.device_id)];
    if (i.all === true || i.all === 'true') return db.prepare('SELECT device_id FROM devices').all().map((r) => r.device_id);
    return null;
  };

  // The policy is the full desired state: the client treats every missing key as released.
  adminActions.setPolicy = (i) => {
    let raw = i.policy;
    if (typeof raw === 'string') raw = parse(raw);
    if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return { success: false, error: 'policy object required' };
    const ids = targets(i);
    if (!ids) return { success: false, error: 'device_id or all=true required' };
    const { policy, errors } = normalizePolicy(raw);
    if (errors.length) return { success: false, error: errors.join('; ') };
    const json = JSON.stringify(policy);
    let delivered = 0;
    for (const id of ids) {
      db.prepare('UPDATE devices SET policy = ? WHERE device_id = ?').run(json, id);
      if (sendTo(id, 'settings:device_policy', policy)) delivered++;
    }
    return { success: true, policy, devices: ids.length, delivered };
  };

  // A wrong network can strand devices, so this is a dry run unless confirm=true.
  adminActions.setNetwork = (i) => {
    const type = String(i.network_type || '');
    if (!type) return { success: false, error: 'network_type required (custom, or any other value to return to the HopToDesk network)' };
    let apiJson = i.api_json;
    if (typeof apiJson === 'string') apiJson = parse(apiJson);
    if (type === 'custom') {
      const hostOk = apiJson && ((apiJson.rendezvous && apiJson.rendezvous.host) || (apiJson.rendezvousssl && apiJson.rendezvousssl.host));
      if (!hostOk || !Array.isArray(apiJson.turnservers)) {
        return { success: false, error: 'custom needs api_json with a rendezvous or rendezvousssl host and a turnservers array' };
      }
    } else {
      apiJson = null;
    }
    const ids = targets(i);
    if (!ids) return { success: false, error: 'device_id or all=true required' };
    const live = ids.filter((id) => sockets.has(id));
    if (i.confirm !== true && i.confirm !== 'true') {
      return { success: true, dry_run: true, would_send_to: live, offline: ids.length - live.length };
    }
    let delivered = 0;
    for (const id of live) {
      if (sendTo(id, 'settings:network', { network_type: type, api_json: apiJson })) delivered++;
    }
    return { success: true, delivered, offline: ids.length - live.length };
  };

  adminActions.getSessions = (i) => {
    const per = Math.min(Number(i.per_page) || 50, 500);
    const rows = i.device_id
      ? db.prepare('SELECT * FROM sessions WHERE device_id = ? ORDER BY id DESC LIMIT ?').all(String(i.device_id), per)
      : db.prepare('SELECT * FROM sessions ORDER BY id DESC LIMIT ?').all(per);
    return { success: true, sessions: rows };
  };

  nsp.on('connection', (socket) => {
    const idOf = () => {
      for (const [id, s] of sockets) if (s === socket) return id;
      return null;
    };
    socket.on('remote_session_start', (d) => {
      const id = idOf();
      if (!id) return;
      d = d || {};
      db.prepare('INSERT INTO sessions (device_id, started_at, session_type, remote_ip, peer_name, issue) VALUES (?,?,?,?,?,?)')
        .run(id, now(), String(d.session_type || 'screen'), String(d.remote_ip || ''), String(d.peer_name || ''), String(d.issue || ''));
    });
    socket.on('remote_session_end', (d) => {
      const id = idOf();
      if (!id) return;
      d = d || {};
      db.prepare('UPDATE sessions SET ended_at = ?, reason = ? WHERE id = (SELECT MAX(id) FROM sessions WHERE device_id = ? AND ended_at IS NULL)')
        .run(now(), String(d.reason || ''), id);
    });
  });
};
