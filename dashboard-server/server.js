'use strict';
const crypto = require('crypto');
const http = require('http');
const path = require('path');
const express = require('express');
const { DatabaseSync } = require('node:sqlite');
const { Server } = require('socket.io');
const { createAuth } = require('./auth');

const PORT = Number(process.env.PORT || 3000);
const BIND = process.env.BIND || '0.0.0.0';
const DB_PATH = process.env.DB_PATH || './dashboard.db';
const ACCOUNT_ID = process.env.ACCOUNT_ID || 'acct-1';
const ACCOUNT_NAME = process.env.ACCOUNT_NAME || 'My Organization';
const MAX_DEVICES = Number(process.env.MAX_DEVICES || 0);

let auth;
try {
  auth = createAuth(process.env);
} catch (e) {
  console.error(e.message);
  process.exit(1);
}
if (auth.mode === 'none') console.warn('WARNING: AUTH_MODE=none, the admin API has no authentication of its own');

const db = new DatabaseSync(DB_PATH);
db.exec('PRAGMA journal_mode = WAL');
db.exec(`
CREATE TABLE IF NOT EXISTS invites (
  code TEXT PRIMARY KEY, account_id TEXT NOT NULL, account_name TEXT NOT NULL,
  enrollment_token TEXT NOT NULL, created_at INTEGER NOT NULL, revoked INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS devices (
  device_id TEXT PRIMARY KEY, account_id TEXT NOT NULL, device_key TEXT NOT NULL,
  name TEXT, computer_name TEXT, os TEXT, mac TEXT, local_ip TEXT,
  system TEXT, heartbeat TEXT, policy TEXT,
  online INTEGER NOT NULL DEFAULT 0, in_session INTEGER NOT NULL DEFAULT 0,
  last_seen INTEGER, created_at INTEGER NOT NULL
);
`);

const now = () => Date.now();
const rand = (n) => crypto.randomBytes(n).toString('hex');
const safeEq = (a, b) => {
  const x = Buffer.from(String(a));
  const y = Buffer.from(String(b));
  return x.length === y.length && crypto.timingSafeEqual(x, y);
};
const parse = (s) => {
  try { return s ? JSON.parse(s) : null; } catch (e) { return null; }
};
const own = (o, k) => Object.prototype.hasOwnProperty.call(o, k);

const app = express();
const tp = process.env.TRUST_PROXY;
if (tp) app.set('trust proxy', tp === 'true' ? 1 : (/^\d+$/.test(tp) ? Number(tp) : tp));
app.use((req, res, next) => {
  res.set('X-Content-Type-Options', 'nosniff');
  res.set('X-Frame-Options', 'DENY');
  res.set('Referrer-Policy', 'no-referrer');
  res.set('Permissions-Policy', 'camera=(), microphone=(), geolocation=()');
  res.set('Content-Security-Policy', "frame-ancestors 'none'; base-uri 'self'; object-src 'none'; form-action 'self'");
  if (req.secure) res.set('Strict-Transport-Security', 'max-age=15552000');
  next();
});
app.use(express.urlencoded({ extended: false }));
app.use(express.json({ limit: '1mb' }));
app.use((req, res, next) => { console.log(new Date().toISOString(), req.method, req.originalUrl.replace(/(device_key|invite_code|enrollment_token|password)=[^&]*/g, '$1=***')); next(); });

const server = http.createServer(app);
const io = new Server(server, { transports: ['websocket'], pingInterval: 25000, pingTimeout: 20000 });
const nsp = io.of('/device');
const sockets = new Map();

function sendTo(deviceId, event, data) {
  const s = sockets.get(deviceId);
  if (!s) return false;
  s.emit(event, data);
  return true;
}

function getInvite(code) {
  return db.prepare('SELECT * FROM invites WHERE code = ? AND revoked = 0').get(String(code || '').trim());
}

function publicDevice(r) {
  return {
    device_id: r.device_id, account_id: r.account_id, name: r.name, computer_name: r.computer_name,
    os: r.os, mac: r.mac, local_ip: r.local_ip, online: !!r.online && sockets.has(r.device_id),
    in_session: !!r.in_session, last_seen: r.last_seen, created_at: r.created_at,
    policy: parse(r.policy), system: parse(r.system), heartbeat: parse(r.heartbeat)
  };
}

// Device-facing actions: protected by invite codes and device keys, never by admin auth.
const deviceActions = {
  validateInvite(i) {
    const inv = getInvite(i.invite_code);
    if (!inv) return { success: false, message: 'Invalid invite code' };
    return {
      success: true,
      invite: {
        enrollment_token: inv.enrollment_token, dashboard_user_id: inv.account_id,
        invite_type: 'standard', account_name: inv.account_name
      }
    };
  },

  registerDevice(i) {
    const id = String(i.device_id || '');
    if (!id) return { success: false, error: 'device_id required' };
    const existing = db.prepare('SELECT * FROM devices WHERE device_id = ?').get(id);
    const keyOk = existing && i.device_key && safeEq(i.device_key, existing.device_key);
    let inv = null;
    if (!keyOk) {
      inv = i.invite_code
        ? getInvite(i.invite_code)
        : db.prepare('SELECT * FROM invites WHERE enrollment_token = ? AND revoked = 0').get(String(i.enrollment_token || ''));
      if (!inv) return { success: false, error: 'Invalid invite code' };
    }
    if (existing && !keyOk) {
      // An invite code can re-enroll a device that lost its key, so the event is written to the audit log.
      try {
        db.prepare('INSERT INTO audit (at, user, device_id, action, detail, result) VALUES (?,?,?,?,?,?)')
          .run(now(), 'device', id, 'device_reenrolled', 'an existing device registered again with an invite code, its key was replaced', 'ok');
      } catch (e) { /* the audit table is created by a later module */ }
    }
    if (!existing && MAX_DEVICES > 0) {
      const n = db.prepare('SELECT COUNT(*) AS n FROM devices').get().n;
      if (n >= MAX_DEVICES) return { success: false, code: 'device_limit', error: 'Device limit reached' };
    }
    const accountId = keyOk ? existing.account_id : inv.account_id;
    const accountName = inv ? inv.account_name : ACCOUNT_NAME;
    const key = keyOk ? existing.device_key : rand(32);
    db.prepare(`INSERT INTO devices (device_id, account_id, device_key, name, computer_name, os, mac, created_at)
      VALUES (@id, @acc, @key, @name, @cn, @os, @mac, @t)
      ON CONFLICT(device_id) DO UPDATE SET account_id=@acc, device_key=@key,
        computer_name=@cn, os=@os, mac=@mac`).run({
      id, acc: accountId, key, name: i.device_name || i.computer_name || id,
      cn: i.computer_name || '', os: i.os || '', mac: i.mac_address || '', t: now()
    });
    return { success: true, device_key: key, dashboard_user_id: accountId, account_name: accountName };
  },

  getNetworkSettingsByInvite(i) {
    // The network settings can include TURN credentials, so only a valid invite or a registered device gets them.
    const dev = i.device_id && i.device_key ? db.prepare('SELECT device_key FROM devices WHERE device_id = ?').get(String(i.device_id)) : null;
    if (!getInvite(i.invite_code) && !(dev && safeEq(i.device_key, dev.device_key))) return { success: false };
    const e = process.env;
    if (!e.SIGNAL_HOST && !e.SIGNAL_SSL_HOST) return { success: false };
    const out = { success: true, network_type: 'custom' };
    if (e.SIGNAL_HOST) { out.rendezvous_host = e.SIGNAL_HOST; out.rendezvous_port = e.SIGNAL_PORT || '80'; }
    if (e.SIGNAL_SSL_HOST) { out.rendezvousssl_host = e.SIGNAL_SSL_HOST; out.rendezvousssl_port = e.SIGNAL_SSL_PORT || '443'; }
    if (e.TURN_HOST) {
      out.turn_host = e.TURN_HOST; out.turn_port = e.TURN_PORT || '3478';
      out.turn_username = e.TURN_USERNAME || ''; out.turn_password = e.TURN_PASSWORD || '';
      out.turn_protocol = e.TURN_PROTOCOL || 'turn';
    }
    return out;
  }
};

// Admin actions: served only on /admin/api. extensions.js and backstage.js add more.
const adminActions = {
  createInvite(i) {
    const code = rand(8).toUpperCase();
    db.prepare('INSERT INTO invites (code, account_id, account_name, enrollment_token, created_at) VALUES (?,?,?,?,?)')
      .run(code, i.account_id || ACCOUNT_ID, i.account_name || ACCOUNT_NAME, rand(24), now());
    return { success: true, invite_code: code };
  },

  getDevices(i) {
    let rows = db.prepare('SELECT * FROM devices ORDER BY name').all().map(publicDevice);
    if (i.search) {
      const q = String(i.search).toLowerCase();
      rows = rows.filter((d) => [d.device_id, d.name, d.computer_name, d.os].some((v) => String(v || '').toLowerCase().includes(q)));
    }
    if (i.status === 'online') rows = rows.filter((d) => d.online);
    if (i.status === 'offline') rows = rows.filter((d) => !d.online);
    const per = Math.min(Number(i.per_page) || 50, 500);
    const page = Math.max(Number(i.page) || 1, 1);
    return {
      success: true, devices: rows.slice((page - 1) * per, page * per), total: rows.length,
      page, per_page: per, total_pages: Math.max(Math.ceil(rows.length / per), 1)
    };
  },

  getDeviceDetails(i) {
    const r = db.prepare('SELECT * FROM devices WHERE device_id = ?').get(String(i.device_id || ''));
    return r ? { success: true, device: publicDevice(r) } : { success: false, code: 'not_found' };
  },

  setDeviceName(i) {
    db.prepare('UPDATE devices SET name = ? WHERE device_id = ?').run(String(i.name || ''), String(i.device_id || ''));
    return { success: true, delivered: sendTo(i.device_id, 'settings:device_name', { name: i.name }) };
  },

  setPassword(i) {
    const change_id = rand(8);
    const delivered = sendTo(String(i.device_id || ''), 'settings:password', { change_id, password: String(i.password || '') });
    return { success: delivered, change_id, delivered };
  },

  wakeDevice(i) {
    const r = db.prepare('SELECT * FROM devices WHERE device_id = ?').get(String(i.device_id || ''));
    if (!r) return { success: false, code: 'not_found' };
    if (!r.mac) return { success: false, code: 'no_mac' };
    const relay = db.prepare('SELECT device_id FROM devices WHERE account_id = ? AND device_id != ?').all(r.account_id, r.device_id)
      .find((x) => sockets.has(x.device_id));
    if (!relay) return { success: true, ok: false, reason: 'no_lan_relay' };
    sendTo(relay.device_id, 'wol:send', { target_mac: r.mac });
    return { success: true, ok: true, relays_used: 1 };
  },

  deleteDevice(i) {
    const id = String(i.device_id || '');
    sendTo(id, 'unlinked', {});
    db.prepare('DELETE FROM devices WHERE device_id = ?').run(id);
    return { success: true };
  }
};

async function dispatch(table, req, res, extra) {
  const action = String(req.query.action || (req.body && req.body.action) || '');
  const input = Object.assign({}, req.query, req.body || {}, extra || {});
  try {
    if (!own(table, action)) return res.status(404).json({ success: false, code: 'not_supported', error: 'unsupported action' });
    return res.json(await table[action](input));
  } catch (e) {
    console.error('api', action, e);
    return res.status(500).json({ success: false, error: 'server_error' });
  }
}

app.get('/healthz', (req, res) => res.json({ ok: true }));

app.all('/api', (req, res) => dispatch(deviceActions, req, res));

app.all('/admin/api', async (req, res) => {
  const a = await auth.authenticate(req);
  if (!a.ok) return res.status(401).json({ success: false, error: 'unauthorized' });
  return dispatch(adminActions, req, res, { _user: a.user, _session: a.session });
});

app.use('/admin', express.static(path.join(__dirname, 'public')));

nsp.on('connection', (socket) => {
  const accountId = String(socket.handshake.query.dashboard_user_id || '');
  let deviceId = null;
  const touch = (extra) => {
    if (!deviceId) return;
    db.prepare('UPDATE devices SET last_seen = ?, online = 1 WHERE device_id = ?').run(now(), deviceId);
    if (extra) extra();
  };

  socket.onAny((event) => {
    if (process.env.DEBUG_EVENTS) console.log('[event]', deviceId || '-', event);
  });

  socket.on('register', (d) => {
    d = d || {};
    const row = db.prepare('SELECT * FROM devices WHERE device_id = ?').get(String(d.device_id || ''));
    if (!row || !d.device_key || !safeEq(d.device_key, row.device_key) || row.account_id !== accountId) {
      socket.emit('error', { code: 'device_key_invalid' });
      return;
    }
    deviceId = row.device_id;
    // The app and the Windows service both register the same device; extensions.js tracks every socket.
    sockets.set(deviceId, socket);
    db.prepare(`UPDATE devices SET online = 1, last_seen = ?, computer_name = ?, os = ?, mac = ?, local_ip = ?, system = ?
      WHERE device_id = ?`).run(now(), d.computer_name || row.computer_name, d.os || row.os, d.mac_address || row.mac,
      d.local_ip || row.local_ip, d.system ? JSON.stringify(d.system) : row.system, deviceId);
    const reply = {
      dashboard_user_id: row.account_id, device_id: deviceId, device_key: row.device_key,
      device_name: row.name || d.requested_name || d.computer_name || deviceId
    };
    const policy = parse(row.policy);
    if (policy) reply.device_policy = policy;
    socket.emit('registered', reply);
  });

  socket.on('heartbeat', (d) => {
    if (!deviceId) return;
    d = d || {};
    touch(() => {
      db.prepare('UPDATE devices SET heartbeat = ?, in_session = ? WHERE device_id = ?').run(JSON.stringify(d), d.in_session ? 1 : 0, deviceId);
      if (d.system) db.prepare('UPDATE devices SET system = ? WHERE device_id = ?').run(JSON.stringify(d.system), deviceId);
    });
    socket.emit('heartbeat_ack', {});
  });

  socket.on('device:set_name', (d) => {
    if (deviceId && d && d.name) db.prepare('UPDATE devices SET name = ? WHERE device_id = ?').run(String(d.name), deviceId);
  });
  socket.on('host_restarting', () => socket.emit('host_restarting_ack', {}));
  socket.on('app_restarted', () => socket.emit('app_restarted_ack', {}));
  socket.on('log_token:request', () => socket.emit('log_token', { token: rand(16) }));
  socket.on('settings:password_result', (d) => console.log('password change', JSON.stringify(d)));
  socket.on('site_off', () => {
    if (deviceId) db.prepare('UPDATE devices SET online = 0 WHERE device_id = ?').run(deviceId);
  });

  socket.on('disconnect', () => {
    if (deviceId && sockets.get(deviceId) === socket) {
      sockets.delete(deviceId);
      db.prepare('UPDATE devices SET online = 0, in_session = 0, last_seen = ? WHERE device_id = ?').run(now(), deviceId);
    }
  });
});

const ctx = { db, nsp, sockets, sendTo, adminActions, deviceActions, auth, parse, now, app };
require('./extensions')(ctx);
require('./clientsettings')(ctx);
require('./backstage')(ctx);
require('./policy')(ctx);
require('./version')(ctx);
const auditkeeper = require('./auditkeeper')(ctx);
require('./passwords')(ctx);
require('./notes')(ctx);
ctx.enrollment = require('./enrollment')(ctx);
require('./devicebulk')(ctx);
require('./tickets')(ctx);
require('./admins')(ctx);
auditkeeper.guard();
require('./localauth')(ctx);

db.prepare('UPDATE devices SET online = 0, in_session = 0').run();
server.listen(PORT, BIND, () => console.log('dashboard-server listening on ' + BIND + ':' + PORT + ' (admin auth: ' + auth.mode + ')'));

process.on('SIGTERM', () => {
  io.close();
  server.close(() => process.exit(0));
  setTimeout(() => process.exit(0), 3000).unref();
});
