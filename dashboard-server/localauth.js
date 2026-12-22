'use strict';
// Local sign-in for the dashboard: username + password, mandatory TOTP (or backup code), server-side sessions.
const crypto = require('crypto');
const fs = require('fs');
const net = require('net');
const path = require('path');
const { promisify } = require('util');
const scrypt = promisify(crypto.scrypt);

const sha = (s) => crypto.createHash('sha256').update(String(s)).digest('hex');
const rnd = (n) => crypto.randomBytes(n).toString('base64url');
const safeEq = (a, b) => {
  const x = Buffer.from(String(a));
  const y = Buffer.from(String(b));
  return x.length === y.length && crypto.timingSafeEqual(x, y);
};
const num = (v, d) => (Number.isFinite(Number(v)) && Number(v) > 0 ? Number(v) : d);
const parseJson = (s) => { try { return s ? JSON.parse(s) : null; } catch (e) { return null; } };

const B32 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567';
function b32(buf) {
  let bits = 0;
  let val = 0;
  let out = '';
  for (const b of buf) {
    val = (val << 8) | b;
    bits += 8;
    while (bits >= 5) {
      out += B32[(val >>> (bits - 5)) & 31];
      bits -= 5;
      val &= (1 << bits) - 1;
    }
  }
  if (bits > 0) out += B32[(val << (5 - bits)) & 31];
  return out;
}

function hotp(secret, counter) {
  const b = Buffer.alloc(8);
  b.writeBigUInt64BE(BigInt(counter));
  const h = crypto.createHmac('sha1', secret).update(b).digest();
  const o = h[19] & 15;
  const n = ((h[o] & 0x7f) << 24) | (h[o + 1] << 16) | (h[o + 2] << 8) | h[o + 3];
  return String(n % 1000000).padStart(6, '0');
}
// Returns the matching time step, or null. A step at or below lastStep was already used.
function totpCheck(secret, code, lastStep, at) {
  const step = Math.floor((at || Date.now()) / 30000);
  let hit = null;
  for (const d of [-1, 0, 1]) {
    const s = step + d;
    if (safeEq(hotp(secret, s), code) && s > lastStep && hit === null) hit = s;
  }
  return hit;
}

const N = 32768;
async function hashPw(pw) {
  const salt = crypto.randomBytes(16);
  const dk = await scrypt(String(pw).normalize('NFKC'), salt, 64, { N, r: 8, p: 1, maxmem: 96 * 1024 * 1024 });
  return ['scrypt', N, 8, 1, salt.toString('base64'), dk.toString('base64')].join('$');
}
async function verifyPw(pw, stored) {
  const p = String(stored).split('$');
  if (p.length !== 6 || p[0] !== 'scrypt') return false;
  const want = Buffer.from(p[5], 'base64');
  const dk = await scrypt(String(pw).normalize('NFKC'), Buffer.from(p[4], 'base64'), want.length,
    { N: Number(p[1]), r: Number(p[2]), p: Number(p[3]), maxmem: 96 * 1024 * 1024 });
  return crypto.timingSafeEqual(dk, want);
}

function passwordProblem(pw, username) {
  pw = String(pw || '');
  if (pw.length < 12) return 'Use at least 12 characters.';
  if (pw.length > 256) return 'That password is too long.';
  if (new Set(pw).size < 5) return 'That password is too repetitive.';
  if (username && pw.toLowerCase().includes(String(username).toLowerCase())) return 'The password must not contain the username.';
  return null;
}

// Server-side security settings, read from security.json (never writable through the dashboard).
const defaultConfig = () => ({
  lockout: { threshold: 5, base_seconds: 30, max_minutes: 15 },
  limits: { ip_attempts: 30, window_minutes: 10 },
  session: { idle_minutes: num(process.env.SESSION_IDLE_MINUTES, 120), max_hours: num(process.env.SESSION_MAX_HOURS, 12), stepup_minutes: 10 },
  branding: { product_name: '', tagline: '', points: [], company_name: '', contact_email: '', privacy_email: '', security_email: '', legal_effective_date: '', retention: '', network_provider: '', show_legal: true, logo_style: 'auto', logo_height: 96 },
  webauthn: { rp_id: '', rp_name: 'Device Dashboard', origins: [], require_device_bound: false, allow_totp_fallback: true, allow_localhost: true },
  trusted_ips: [],
  _bl: null
});
function loadConfig(file) {
  const cfg = defaultConfig();
  const warnings = [];
  let raw = null;
  let found = false;
  try { raw = fs.readFileSync(file, 'utf8'); found = true; } catch (e) {
    if (e.code !== 'ENOENT') return { ok: false, found: true, cfg, warnings: ['cannot read ' + file + ': ' + e.message] };
  }
  if (raw === null) return { ok: true, found, cfg, warnings };
  let j;
  try { j = JSON.parse(raw); } catch (e) { return { ok: false, found, cfg, warnings: ['invalid JSON: ' + e.message] }; }
  if (!j || typeof j !== 'object' || Array.isArray(j)) return { ok: false, found, cfg, warnings: ['the file must contain a JSON object'] };
  const pick = (sec, key, lo, hi) => {
    const v = j[sec] && j[sec][key];
    if (v === undefined) return;
    if (typeof v !== 'number' || !Number.isFinite(v) || v < lo || v > hi) { warnings.push(sec + '.' + key + ' must be a number from ' + lo + ' to ' + hi + ', using ' + cfg[sec][key]); return; }
    cfg[sec][key] = v;
  };
  pick('lockout', 'threshold', 3, 50);
  pick('lockout', 'base_seconds', 5, 3600);
  pick('lockout', 'max_minutes', 1, 1440);
  pick('limits', 'ip_attempts', 5, 1000);
  pick('limits', 'window_minutes', 1, 1440);
  pick('session', 'idle_minutes', 5, 10080);
  pick('session', 'max_hours', 1, 720);
  pick('session', 'stepup_minutes', 1, 60);
  if (j.branding !== undefined) {
    const w = j.branding;
    if (!w || typeof w !== 'object' || Array.isArray(w)) warnings.push('branding must be an object');
    else {
      const LIM = { product_name: 60, tagline: 160, company_name: 100, contact_email: 120, privacy_email: 120, security_email: 120, legal_effective_date: 40, retention: 80, network_provider: 80 };
      const clean = (v) => String(v).replace(/[\u0000-\u001f\u007f<>]/g, '').trim();
      for (const k of Object.keys(LIM)) {
        if (w[k] === undefined || w[k] === '') continue;
        const v = typeof w[k] === 'string' ? clean(w[k]) : '';
        if (!v || v.length > LIM[k]) { warnings.push('branding.' + k + ' must be text up to ' + LIM[k] + ' characters, ignored'); continue; }
        if (/_email$/.test(k) && !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(v)) { warnings.push('branding.' + k + ' must be an email address, ignored'); continue; }
        cfg.branding[k] = v;
      }
      if (w.points !== undefined) {
        if (!Array.isArray(w.points) || w.points.length > 5 || w.points.some((x) => typeof x !== 'string' || clean(x).length > 80)) warnings.push('branding.points must be up to 5 short lines of text, ignored');
        else cfg.branding.points = w.points.map(clean).filter(Boolean);
      }
      if (w.logo_style !== undefined) {
        if (['auto', 'transparent', 'plate'].includes(w.logo_style)) cfg.branding.logo_style = w.logo_style;
        else warnings.push('branding.logo_style must be "auto", "transparent" or "plate", ignored');
      }
      if (w.logo_height !== undefined) {
        const n = Number(w.logo_height);
        if (Number.isInteger(n) && n >= 32 && n <= 220) cfg.branding.logo_height = n;
        else warnings.push('branding.logo_height must be a whole number from 32 to 220, ignored');
      }
      if (w.show_legal !== undefined) {
        if (typeof w.show_legal === 'boolean') cfg.branding.show_legal = w.show_legal;
        else warnings.push('branding.show_legal must be true or false, ignored');
      }
    }
  }
  if (j.webauthn !== undefined) {
    const w = j.webauthn;
    if (!w || typeof w !== 'object' || Array.isArray(w)) warnings.push('webauthn must be an object');
    else {
      if (w.rp_id !== undefined && w.rp_id !== '') {
        if (typeof w.rp_id === 'string' && /^(localhost|([a-z0-9-]+\.)+[a-z]{2,})$/i.test(w.rp_id.trim())) cfg.webauthn.rp_id = w.rp_id.trim().toLowerCase();
        else warnings.push('webauthn.rp_id must be a hostname such as dashboard.example.com, ignored');
      }
      if (w.rp_name !== undefined) {
        if (typeof w.rp_name === 'string' && w.rp_name.trim() && w.rp_name.length <= 60) cfg.webauthn.rp_name = w.rp_name.trim();
        else warnings.push('webauthn.rp_name must be up to 60 characters, ignored');
      }
      if (w.origins !== undefined) {
        if (!Array.isArray(w.origins)) warnings.push('webauthn.origins must be a list');
        else {
          for (const o of w.origins) {
            try {
              const u = new URL(String(o));
              if (u.protocol !== 'https:' && u.hostname !== 'localhost') throw new Error('not https');
              cfg.webauthn.origins.push(u.origin);
            } catch (e) { warnings.push('webauthn.origins: "' + o + '" must be an https address, ignored'); }
          }
        }
      }
      for (const k of ['require_device_bound', 'allow_totp_fallback', 'allow_localhost']) {
        if (w[k] === undefined) continue;
        if (typeof w[k] === 'boolean') cfg.webauthn[k] = w[k];
        else warnings.push('webauthn.' + k + ' must be true or false, ignored');
      }
    }
  }
  if (j.trusted_ips !== undefined) {
    if (!Array.isArray(j.trusted_ips)) warnings.push('trusted_ips must be a list');
    else {
      const bl = new net.BlockList();
      for (const e of j.trusted_ips) {
        const m = /^([0-9a-fA-F:.]+)(?:\/(\d{1,3}))?$/.exec(String(e).trim());
        const fam = m ? net.isIP(m[1]) : 0;
        if (!fam) { warnings.push('trusted_ips: "' + e + '" is not an IP address or range, ignored'); continue; }
        const kind = fam === 4 ? 'ipv4' : 'ipv6';
        if (m[2] !== undefined) {
          const pre = Number(m[2]);
          if (pre > (fam === 4 ? 32 : 128) || pre < (fam === 4 ? 8 : 16)) { warnings.push('trusted_ips: "' + e + '" is invalid or far too broad, ignored'); continue; }
          bl.addSubnet(m[1], pre, kind);
        } else bl.addAddress(m[1], kind);
        cfg.trusted_ips.push(String(e).trim());
      }
      cfg._bl = bl;
    }
  }
  return { ok: true, found, cfg, warnings };
}

// Setup links and recovery: shared by the server and the command line.
function core(db, now) {
  db.exec(`
    CREATE TABLE IF NOT EXISTS local_auth (
      admin_id INTEGER PRIMARY KEY, username TEXT NOT NULL UNIQUE COLLATE NOCASE, pw_hash TEXT, pw_changed_at INTEGER,
      totp_secret TEXT, totp_enabled INTEGER NOT NULL DEFAULT 0, totp_step INTEGER NOT NULL DEFAULT 0,
      backup_codes TEXT NOT NULL DEFAULT '[]', failed INTEGER NOT NULL DEFAULT 0, locked_until INTEGER NOT NULL DEFAULT 0,
      setup_hash TEXT, setup_expires INTEGER, created_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS auth_control (key TEXT PRIMARY KEY, value TEXT);
    CREATE TABLE IF NOT EXISTS passkeys (
      id TEXT PRIMARY KEY, admin_id INTEGER NOT NULL, rp_id TEXT NOT NULL, public_key BLOB NOT NULL, counter INTEGER NOT NULL DEFAULT 0,
      transports TEXT, device_type TEXT, backed_up INTEGER NOT NULL DEFAULT 0, name TEXT, created_at INTEGER NOT NULL, last_used INTEGER
    );
    CREATE TABLE IF NOT EXISTS admin_sessions (
      id_hash TEXT PRIMARY KEY, admin_id INTEGER NOT NULL, csrf TEXT NOT NULL, created_at INTEGER NOT NULL,
      last_seen INTEGER NOT NULL, expires_at INTEGER NOT NULL, ip TEXT, ua TEXT
    );
  `);
  try { db.exec('ALTER TABLE admin_sessions ADD COLUMN stepup_until INTEGER NOT NULL DEFAULT 0'); } catch (e) { /* column exists */ }
  const SETUP_TTL = num(process.env.SETUP_LINK_HOURS, 24) * 3600000;
  function issueSetup(adminId, username, reset) {
    const token = rnd(32);
    const exp = now() + SETUP_TTL;
    const row = db.prepare('SELECT * FROM local_auth WHERE admin_id = ?').get(adminId);
    if (!row) {
      db.prepare('INSERT INTO local_auth (admin_id, username, setup_hash, setup_expires, created_at) VALUES (?,?,?,?,?)')
        .run(adminId, username, sha(token), exp, now());
    } else if (reset) {
      db.prepare(`UPDATE local_auth SET pw_hash = NULL, totp_secret = NULL, totp_enabled = 0, totp_step = 0, backup_codes = '[]',
        failed = 0, locked_until = 0, setup_hash = ?, setup_expires = ? WHERE admin_id = ?`).run(sha(token), exp, adminId);
      db.prepare('DELETE FROM admin_sessions WHERE admin_id = ?').run(adminId);
      db.prepare('DELETE FROM passkeys WHERE admin_id = ?').run(adminId);
    } else if (row.pw_hash) {
      return null;
    } else {
      db.prepare('UPDATE local_auth SET setup_hash = ?, setup_expires = ? WHERE admin_id = ?').run(sha(token), exp, adminId);
    }
    return { token, expires_at: exp, path: 'login.html#setup=' + token };
  }
  return { issueSetup };
}

module.exports = function install(ctx) {
  const { db, app, auth, adminActions, now } = ctx;
  const env = process.env;
  const secret = env.SECRET_KEY;
  if (!secret) {
    console.warn('local sign-in is OFF: set SECRET_KEY in the environment to enable it');
    return;
  }
  const encKey = Buffer.from(crypto.hkdfSync('sha256', secret, 'htd-local-auth', 'enc', 32));
  const macKey = Buffer.from(crypto.hkdfSync('sha256', secret, 'htd-local-auth', 'mac', 32));
  const enc = (buf) => {
    const iv = crypto.randomBytes(12);
    const c = crypto.createCipheriv('aes-256-gcm', encKey, iv);
    const ct = Buffer.concat([c.update(buf), c.final()]);
    return ['v1', iv.toString('base64url'), c.getAuthTag().toString('base64url'), ct.toString('base64url')].join('.');
  };
  const dec = (s) => {
    const p = String(s).split('.');
    const d = crypto.createDecipheriv('aes-256-gcm', encKey, Buffer.from(p[1], 'base64url'));
    d.setAuthTag(Buffer.from(p[2], 'base64url'));
    return Buffer.concat([d.update(Buffer.from(p[3], 'base64url')), d.final()]);
  };
  const mac = (s) => crypto.createHmac('sha256', macKey).update(s).digest('hex');

  const { issueSetup } = core(db, now);
  let passkeysApi = null;
  const REQUIRE_MFA = env.AUTH_REQUIRE_MFA !== 'false';
  const CONFIG_FILE = path.resolve(env.SECURITY_CONFIG || path.join(__dirname, 'security.json'));
  let cfg = defaultConfig();
  let cfgStamp = null;
  let lastFlat = null;
  const flat = (c) => ({
    'lockout.threshold': c.lockout.threshold,
    'lockout.base_seconds': c.lockout.base_seconds,
    'lockout.max_minutes': c.lockout.max_minutes,
    'limits.ip_attempts': c.limits.ip_attempts,
    'limits.window_minutes': c.limits.window_minutes,
    'session.idle_minutes': c.session.idle_minutes,
    'session.max_hours': c.session.max_hours,
    'session.stepup_minutes': c.session.stepup_minutes,
    'branding.company_name': c.branding.company_name || '(not set)',
    'branding.show_legal': c.branding.show_legal,
    'webauthn.rp_id': c.webauthn.rp_id || '(not set: uses the address in the browser)',
    'webauthn.origins': c.webauthn.origins.length ? c.webauthn.origins.join(', ') : '(default: https://<rp_id>)',
    'webauthn.rp_name': c.webauthn.rp_name,
    'webauthn.require_device_bound': c.webauthn.require_device_bound,
    'webauthn.allow_totp_fallback': c.webauthn.allow_totp_fallback,
    'webauthn.allow_localhost': c.webauthn.allow_localhost,
    trusted_ips: c.trusted_ips.length ? c.trusted_ips.join(', ') : '(none)'
  });
  const applyConfig = () => {
    let stamp = 'none';
    try { stamp = String(fs.statSync(CONFIG_FILE).mtimeMs); } catch (e) { stamp = 'none'; }
    if (stamp === cfgStamp) return;
    cfgStamp = stamp;
    const r = loadConfig(CONFIG_FILE);
    for (const w of r.warnings) console.warn('[config] warning: ' + w);
    if (!r.ok) {
      console.warn('[config] file rejected, keeping the previous settings');
      audit('server', 'config_rejected', r.warnings.join('; '), 'denied');
      return;
    }
    cfg = r.cfg;
    let digest = 'none';
    try { digest = sha(fs.readFileSync(CONFIG_FILE)).slice(0, 12); } catch (e) { digest = 'none'; }
    const cur = flat(cfg);
    const changed = [];
    console.log('[config] security settings ' + (lastFlat ? 'reloaded' : 'loaded') + ' ' +
      (r.found ? 'from ' + CONFIG_FILE + ' (sha256 ' + digest + ')' : '(no file, defaults)') + ':');
    for (const k of Object.keys(cur)) {
      const was = lastFlat ? lastFlat[k] : undefined;
      const diff = !!lastFlat && String(was) !== String(cur[k]);
      if (diff) changed.push(k + ' ' + was + ' -> ' + cur[k]);
      console.log('[config]   ' + k + ' = ' + cur[k] + (diff ? '   (was ' + was + ')' : ''));
    }
    if (lastFlat && !changed.length) console.log('[config]   no values changed');
    const brief = 'lock ' + cur['lockout.threshold'] + '/' + cur['lockout.base_seconds'] + 's/' + cur['lockout.max_minutes'] + 'm, ip limit ' +
      cur['limits.ip_attempts'] + '/' + cur['limits.window_minutes'] + 'm, session ' + cur['session.idle_minutes'] + 'm/' + cur['session.max_hours'] +
      'h, step-up ' + cur['session.stepup_minutes'] + 'm, allowed: ' + cur.trusted_ips;
    audit('server', lastFlat ? 'config_reloaded' : 'config_loaded',
      (changed.length ? 'changed: ' + changed.join('; ') + ' | ' : '') + brief + ' | file ' + digest, 'ok');
    lastFlat = cur;
  };
  const logEnv = () => {
    const rows = {
      require_mfa: REQUIRE_MFA,
      'allow_api_tokens (ALLOW_API_TOKENS)': env.ALLOW_API_TOKENS === 'true',
      token_lockdown_active: lockdown(),
      'trust_proxy (TRUST_PROXY)': env.TRUST_PROXY || '(not set)',
      'cookie_secure (COOKIE_SECURE)': env.COOKIE_SECURE || 'auto',
      'public_host (PUBLIC_HOST)': env.PUBLIC_HOST || '(not set)',
      setup_link_hours: num(env.SETUP_LINK_HOURS, 24),
      totp_issuer: ISSUER,
      qr_codes: !!qr,
      security_config_file: CONFIG_FILE
    };
    console.log('[config] environment settings:');
    for (const k of Object.keys(rows)) console.log('[config]   ' + k + ' = ' + rows[k]);
    audit('server', 'startup', 'mfa ' + (REQUIRE_MFA ? 'required' : 'optional') + ', tokens ' + (rows.token_lockdown_active ? 'locked out' : 'allowed') +
      ', trust proxy ' + rows['trust_proxy (TRUST_PROXY)'], 'ok');
  };
  const idleMs = () => cfg.session.idle_minutes * 60000;
  const maxMs = () => cfg.session.max_hours * 3600000;
  const isTrusted = (ip) => {
    let a = String(ip || '');
    if (a.startsWith('::ffff:')) a = a.slice(7);
    const f = net.isIP(a);
    return !!(f && cfg._bl && cfg._bl.check(a, f === 4 ? 'ipv4' : 'ipv6'));
  };
  const TICKET_TTL = 10 * 60000;
  const ISSUER = env.TOTP_ISSUER || 'Device Dashboard';
  const USER_RE = /^[a-z0-9][a-z0-9._-]{2,31}$/;

  let qr = null;
  try { qr = require('qrcode'); } catch (e) { qr = null; }

  const audit = (user, action, detail, result) => {
    console.log('[auth] ' + action + ' user=' + (user || '-') + (result ? ' ' + result : '') + (detail ? ' (' + String(detail).slice(0, 200) + ')' : ''));
    try {
      db.prepare('INSERT INTO audit (at, user, device_id, action, detail, result) VALUES (?,?,?,?,?,?)')
        .run(now(), String(user || ''), '', action, String(detail || '').slice(0, 300), String(result || ''));
    } catch (e) { /* the audit table is created by admins.js */ }
  };

  // Small in-memory rate limiter.
  const hits = new Map();
  const limit = (key, max, windowMs) => {
    const t = now();
    let h = hits.get(key);
    if (!h || h.reset < t) { h = { n: 0, reset: t + windowMs }; hits.set(key, h); }
    h.n += 1;
    return h.n <= max;
  };

  const ipOk = (req, key) => isTrusted(req.ip) || limit(key + req.ip, cfg.limits.ip_attempts, cfg.limits.window_minutes * 60000);

  const pkCount = (row, req) => (passkeysApi ? passkeysApi.count(row.admin_id, req) : 0);
  const totpAllowed = (row, req) => cfg.webauthn.allow_totp_fallback || pkCount(row, req) === 0;

  const tickets = new Map();
  const newTicket = (adminId, stage) => {
    if (tickets.size > 2000) for (const [k, v] of tickets) if (v.exp < now()) tickets.delete(k);
    if (tickets.size > 2000) return null;
    const t = rnd(24);
    tickets.set(sha(t), { adminId, stage, exp: now() + TICKET_TTL, tries: 0, pending: null });
    return t;
  };
  const getTicket = (t, stage) => {
    const k = sha(t || '');
    const v = tickets.get(k);
    if (!v || v.exp < now() || v.stage !== stage) return null;
    return { k, v };
  };

  let dummy = null;
  const dummyHash = () => { if (!dummy) dummy = hashPw(rnd(18)); return dummy; };

  const secure = (req) => (env.COOKIE_SECURE === 'true' ? true : env.COOKIE_SECURE === 'false' ? false : !!req.secure);
  const cookieName = (req) => (secure(req) ? '__Host-htd_session' : 'htd_session');
  const readCookie = (req) => {
    const raw = req.get('cookie') || '';
    for (const part of raw.split(';')) {
      const i = part.indexOf('=');
      if (i < 0) continue;
      const k = part.slice(0, i).trim();
      if (k === '__Host-htd_session' || k === 'htd_session') return part.slice(i + 1).trim();
    }
    return '';
  };
  const setCookie = (req, res, token) => {
    res.append('Set-Cookie', cookieName(req) + '=' + token + '; Path=/; HttpOnly; SameSite=Strict; Max-Age=' + Math.floor(maxMs() / 1000) + (secure(req) ? '; Secure' : ''));
  };
  const clearCookie = (req, res) => {
    res.append('Set-Cookie', cookieName(req) + '=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0' + (secure(req) ? '; Secure' : ''));
  };

  function createSession(req, res, adminId) {
    const token = rnd(32);
    const csrf = rnd(24);
    const t = now();
    db.prepare('INSERT INTO admin_sessions (id_hash, admin_id, csrf, created_at, last_seen, expires_at, ip, ua, stepup_until) VALUES (?,?,?,?,?,?,?,?,?)')
      .run(sha(token), adminId, csrf, t, t, t + maxMs(), String(req.ip || ''), String(req.get('user-agent') || '').slice(0, 200), t + cfg.session.stepup_minutes * 60000);
    const old = db.prepare('SELECT id_hash FROM admin_sessions WHERE admin_id = ? ORDER BY created_at DESC LIMIT -1 OFFSET 10').all(adminId);
    for (const o of old) db.prepare('DELETE FROM admin_sessions WHERE id_hash = ?').run(o.id_hash);
    setCookie(req, res, token);
    return csrf;
  }

  function lookupSession(req) {
    const tok = readCookie(req);
    if (!tok) return null;
    const h = sha(tok);
    const s = db.prepare(`SELECT s.*, a.display_name FROM admin_sessions s JOIN admins a ON a.id = s.admin_id
      WHERE s.id_hash = ? AND a.active = 1`).get(h);
    if (!s) return null;
    const t = now();
    if (s.expires_at < t || t - s.last_seen > idleMs()) {
      db.prepare('DELETE FROM admin_sessions WHERE id_hash = ?').run(h);
      return null;
    }
    if (t - s.last_seen > 60000) db.prepare('UPDATE admin_sessions SET last_seen = ? WHERE id_hash = ?').run(t, h);
    return s;
  }

  const lockdown = () => REQUIRE_MFA && env.ALLOW_API_TOKENS !== 'true' && !!db.prepare(`
    SELECT 1 AS x FROM local_auth l JOIN admins a ON a.id = l.admin_id JOIN roles r ON r.id = a.role_id
    WHERE a.active = 1 AND r.kind = 'global' AND l.totp_enabled = 1 AND l.pw_hash IS NOT NULL LIMIT 1`).get();

  // Sessions are checked first. Tokens keep working until a global admin has finished MFA enrollment.
  const inner = auth.authenticate;
  auth.authenticate = async (req) => {
    const s = lookupSession(req);
    if (s && safeEq(req.get('x-csrf-token') || '', s.csrf)) return { ok: true, user: s.display_name, session: s.id_hash };
    if ((req.get('authorization') || '').startsWith('Bearer ') && lockdown()) return { ok: false };
    return inner(req);
  };

  const sameOrigin = (req) => {
    const o = req.get('origin');
    if (!o) return true;
    try {
      const want = env.PUBLIC_HOST || (req.app.get('trust proxy') && req.get('x-forwarded-host')) || req.get('host');
      return new URL(o).host === String(want).split(',')[0].trim();
    } catch (e) { return false; }
  };

  const send = (res, status, body) => res.status(status).json(Object.assign({ success: status < 400 }, body));
  const fail = (status, error, extra) => ({ status, body: Object.assign({ error }, extra || {}) });
  const generic = () => fail(401, 'Invalid username or password, or the account is temporarily locked.');

  function route(path, fn, needSession) {
    app.post('/admin/auth/' + path, async (req, res) => {
      res.set('Cache-Control', 'no-store');
      try {
        if (!req.is('application/json')) return send(res, 415, { error: 'JSON required' });
        if (!sameOrigin(req)) return send(res, 403, { error: 'Bad origin' });
        let sess = null;
        if (needSession) {
          sess = lookupSession(req);
          if (!sess) return send(res, 401, { error: 'unauthorized' });
          if (needSession !== 'read' && !safeEq(req.get('x-csrf-token') || '', sess.csrf)) return send(res, 403, { error: 'Bad CSRF token' });
        }
        const out = await fn(req, req.body || {}, sess, res);
        return send(res, out.status || 200, out.body || {});
      } catch (e) {
        console.error('auth', path, e.message);
        return send(res, 500, { error: 'server_error' });
      }
    });
  }

  const authRow = (adminId) => db.prepare(`SELECT l.*, a.display_name, a.active FROM local_auth l
    JOIN admins a ON a.id = l.admin_id WHERE l.admin_id = ?`).get(adminId);

  function recordFailure(row, why, ip) {
    const n = row.failed + 1;
    const L = cfg.lockout;
    const lock = n >= L.threshold ? now() + Math.min(L.max_minutes * 60000, L.base_seconds * 1000 * 2 ** (n - L.threshold)) : 0;
    db.prepare('UPDATE local_auth SET failed = ?, locked_until = ? WHERE admin_id = ?').run(n, lock, row.admin_id);
    audit(row.display_name, 'login_failed', why + (ip ? ' from ' + ip : '') + (lock ? ' (locked)' : ''), 'denied');
  }

  function checkSecond(row, code) {
    code = String(code || '').trim();
    if (/^\d{6}$/.test(code)) {
      if (!row.totp_secret) return { ok: false };
      const step = totpCheck(dec(row.totp_secret), code, row.totp_step);
      if (step === null) return { ok: false };
      return { ok: db.prepare('UPDATE local_auth SET totp_step = ? WHERE admin_id = ? AND totp_step < ?').run(step, row.admin_id, step).changes === 1 };
    }
    const norm = code.replace(/[\s-]/g, '').toUpperCase();
    if (norm.length !== 10) return { ok: false };
    const list = parseJson(row.backup_codes) || [];
    const h = mac(norm);
    let idx = -1;
    list.forEach((x, i) => { if (safeEq(x, h)) idx = i; });
    if (idx < 0) return { ok: false };
    const next = list.slice();
    next.splice(idx, 1);
    const r = db.prepare('UPDATE local_auth SET backup_codes = ? WHERE admin_id = ? AND backup_codes = ?').run(JSON.stringify(next), row.admin_id, row.backup_codes);
    return { ok: r.changes === 1, backup: true, left: next.length };
  }

  function newBackupCodes(adminId) {
    const codes = [];
    for (let i = 0; i < 10; i++) {
      const c = b32(crypto.randomBytes(7)).slice(0, 10);
      codes.push(c.slice(0, 5) + '-' + c.slice(5));
    }
    db.prepare('UPDATE local_auth SET backup_codes = ? WHERE admin_id = ?').run(JSON.stringify(codes.map((c) => mac(c.replace('-', '')))), adminId);
    return codes;
  }

  function finishLogin(req, res, row, extra) {
    db.prepare('UPDATE local_auth SET failed = 0, locked_until = 0 WHERE admin_id = ?').run(row.admin_id);
    db.prepare('UPDATE admins SET last_seen = ? WHERE id = ?').run(now(), row.admin_id);
    const csrf = createSession(req, res, row.admin_id);
    audit(row.display_name, 'login', 'local sign-in from ' + req.ip, 'ok');
    return { body: Object.assign({ csrf, name: row.display_name }, extra || {}) };
  }

  route('status', () => ({
    body: {
      local: true, require_mfa: REQUIRE_MFA,
      bootstrap: !db.prepare('SELECT 1 AS x FROM local_auth WHERE pw_hash IS NOT NULL LIMIT 1').get(),
      tokens_allowed: !lockdown()
    }
  }));

  route('login', async (req, b, s, res) => {
    if (!ipOk(req, 'ip:')) return fail(429, 'Too many attempts. Try again later.');
    const trusted = isTrusted(req.ip);
    const username = String(b.username || '').trim().toLowerCase();
    const row = USER_RE.test(username)
      ? db.prepare(`SELECT l.*, a.display_name, a.active FROM local_auth l JOIN admins a ON a.id = l.admin_id WHERE l.username = ?`).get(username)
      : null;
    const have = row && row.pw_hash && row.active;
    const pwOk = await verifyPw(String(b.password || '').slice(0, 300), have ? row.pw_hash : await dummyHash());
    const lockedNow = !!(have && row.locked_until > now());
    if (!have || !pwOk || (lockedNow && !trusted)) {
      if (!have) audit(username.slice(0, 40), 'login_failed', 'unknown account from ' + req.ip, 'denied');
      else if (!pwOk && trusted) audit(row.display_name, 'login_failed', 'bad password from allowed address ' + req.ip + ' (not counted)', 'denied');
      else if (!pwOk && !lockedNow) recordFailure(row, 'bad password', req.ip);
      else if (pwOk) audit(row.display_name, 'login_blocked', 'correct password while locked, from ' + req.ip, 'denied');
      return generic();
    }
    const notice = lockedNow && trusted
      ? 'This account was locked after failed attempts, but you are on an allowed address, so the lock was bypassed.' : undefined;
    if (row.totp_enabled) {
      const t = newTicket(row.admin_id, 'mfa');
      return t ? { body: { stage: 'mfa', ticket: t, notice, passkeys: pkCount(row, req), totp_fallback: totpAllowed(row, req) } } : fail(503, 'Busy. Try again shortly.');
    }
    if (REQUIRE_MFA) {
      const t = newTicket(row.admin_id, 'enroll');
      return t ? { body: { stage: 'enroll', ticket: t, notice } } : fail(503, 'Busy. Try again shortly.');
    }
    return finishLogin(req, res, row, { notice });
  });

  route('mfa', async (req, b, s, res) => {
    if (!ipOk(req, 'mfaip:')) return fail(429, 'Too many attempts. Try again later.');
    const t = getTicket(b.ticket, 'mfa');
    if (!t) return fail(401, 'Sign-in expired. Start again.');
    const row = authRow(t.v.adminId);
    const trusted = isTrusted(req.ip);
    if (!row || !row.active || (row.locked_until > now() && !trusted)) return generic();
    if (!totpAllowed(row, req)) return fail(403, 'This account must sign in with a passkey or security key.');
    if (++t.v.tries > 5) { tickets.delete(t.k); return fail(401, 'Too many wrong codes. Start again.'); }
    const r = checkSecond(row, b.code);
    if (!r.ok) {
      if (trusted) audit(row.display_name, 'login_failed', 'bad second factor from allowed address ' + req.ip + ' (not counted)', 'denied');
      else recordFailure(row, 'bad second factor', req.ip);
      return fail(401, 'That code is not valid.');
    }
    tickets.delete(t.k);
    return finishLogin(req, res, row, r.backup ? { backup_used: true, backup_left: r.left } : {});
  });

  route('enroll/start', async (req, b) => {
    const t = getTicket(b.ticket, 'enroll');
    if (!t) return fail(401, 'Sign-in expired. Start again.');
    const row = authRow(t.v.adminId);
    if (!row || !row.active) return generic();
    t.v.pending = crypto.randomBytes(20);
    const key = b32(t.v.pending);
    const uri = 'otpauth://totp/' + encodeURIComponent(ISSUER) + ':' + encodeURIComponent(row.username) +
      '?secret=' + key + '&issuer=' + encodeURIComponent(ISSUER) + '&algorithm=SHA1&digits=6&period=30';
    let svg = null;
    if (qr) { try { svg = await qr.toString(uri, { type: 'svg', margin: 1 }); } catch (e) { svg = null; } }
    return { body: { key, uri, qr_svg: svg } };
  });

  route('enroll/finish', async (req, b, s, res) => {
    if (!ipOk(req, 'mfaip:')) return fail(429, 'Too many attempts. Try again later.');
    const t = getTicket(b.ticket, 'enroll');
    if (!t || !t.v.pending) return fail(401, 'Start the setup again.');
    const row = authRow(t.v.adminId);
    if (!row || !row.active) return generic();
    if (++t.v.tries > 8) { tickets.delete(t.k); return fail(401, 'Too many wrong codes. Start again.'); }
    const step = totpCheck(t.v.pending, String(b.code || '').trim(), 0);
    if (step === null) return fail(401, 'That code is not valid. Check the time on your phone.');
    db.prepare('UPDATE local_auth SET totp_secret = ?, totp_enabled = 1, totp_step = ? WHERE admin_id = ?').run(enc(t.v.pending), step, row.admin_id);
    const codes = newBackupCodes(row.admin_id);
    tickets.delete(t.k);
    audit(row.display_name, 'mfa_enrolled', 'authenticator app', 'ok');
    return finishLogin(req, res, row, { backup_codes: codes });
  });

  route('setup/check', (req, b) => {
    if (!ipOk(req, 'ip:')) return fail(429, 'Too many attempts. Try again later.');
    const row = db.prepare('SELECT username, setup_expires FROM local_auth WHERE setup_hash = ? AND pw_hash IS NULL').get(sha(b.token || ''));
    if (!row || row.setup_expires < now()) return fail(404, 'This setup link is invalid or has expired.');
    return { body: { username: row.username } };
  });

  route('setup', async (req, b) => {
    if (!ipOk(req, 'ip:')) return fail(429, 'Too many attempts. Try again later.');
    const row = db.prepare(`SELECT l.*, a.display_name, a.active FROM local_auth l JOIN admins a ON a.id = l.admin_id
      WHERE l.setup_hash = ? AND l.pw_hash IS NULL`).get(sha(b.token || ''));
    if (!row || row.setup_expires < now() || !row.active) return fail(404, 'This setup link is invalid or has expired.');
    const bad = passwordProblem(b.password, row.username);
    if (bad) return fail(400, bad);
    const h = await hashPw(b.password);
    const r = db.prepare('UPDATE local_auth SET pw_hash = ?, pw_changed_at = ?, setup_hash = NULL, setup_expires = NULL WHERE admin_id = ? AND setup_hash = ?')
      .run(h, now(), row.admin_id, sha(b.token));
    if (r.changes !== 1) return fail(404, 'This setup link is invalid or has expired.');
    audit(row.display_name, 'password_set', 'setup link used', 'ok');
    const t = newTicket(row.admin_id, 'enroll');
    return t ? { body: { stage: 'enroll', ticket: t } } : fail(503, 'Busy. Try again shortly.');
  });

  route('me', (req, b, s) => {
    const row = authRow(s.admin_id);
    const left = (parseJson(row.backup_codes) || []).length;
    const sessions = db.prepare('SELECT * FROM admin_sessions WHERE admin_id = ? ORDER BY last_seen DESC').all(s.admin_id)
      .map((x) => ({ id: x.id_hash.slice(0, 16), created_at: x.created_at, last_seen: x.last_seen, ip: x.ip, ua: x.ua, current: x.id_hash === s.id_hash }));
    return { body: { name: s.display_name, username: row.username, csrf: s.csrf, backup_left: left, sessions } };
  }, 'read');

  route('stepup', async (req, b, s) => {
    const row = authRow(s.admin_id);
    if (!row.totp_enabled) return { body: { until: 0, skipped: true } };
    if (!ipOk(req, 'mfaip:')) return fail(429, 'Too many attempts. Try again later.');
    const trusted = isTrusted(req.ip);
    if (row.locked_until > now() && !trusted) return generic();
    if (!totpAllowed(row, req)) return fail(403, 'This account must confirm with a passkey or security key.');
    const r = checkSecond(row, b.code);
    if (!r.ok) {
      if (trusted) audit(row.display_name, 'login_failed', 'bad step-up code from allowed address ' + req.ip + ' (not counted)', 'denied');
      else recordFailure(row, 'bad step-up code', req.ip);
      return fail(401, 'That code is not valid. If you just signed in, wait for the next code.');
    }
    const until = now() + cfg.session.stepup_minutes * 60000;
    db.prepare('UPDATE admin_sessions SET stepup_until = ? WHERE id_hash = ?').run(until, s.id_hash);
    audit(row.display_name, 'stepup', 'verified for ' + cfg.session.stepup_minutes + ' min from ' + req.ip, 'ok');
    return { body: { until } };
  }, true);

  route('password', async (req, b, s) => {
    if (!limit('pw:' + s.admin_id, 10, 600000)) return fail(429, 'Too many attempts. Try again later.');
    const row = authRow(s.admin_id);
    if (!(await verifyPw(String(b.current || '').slice(0, 300), row.pw_hash))) return fail(401, 'The current password is wrong.');
    if (!checkSecond(row, b.code).ok) return fail(401, 'That code is not valid.');
    const bad = passwordProblem(b.password, row.username);
    if (bad) return fail(400, bad);
    db.prepare('UPDATE local_auth SET pw_hash = ?, pw_changed_at = ? WHERE admin_id = ?').run(await hashPw(b.password), now(), s.admin_id);
    db.prepare('DELETE FROM admin_sessions WHERE admin_id = ? AND id_hash != ?').run(s.admin_id, s.id_hash);
    audit(row.display_name, 'password_changed', 'own account', 'ok');
    return { body: {} };
  }, true);

  route('backup', async (req, b, s) => {
    if (!limit('pw:' + s.admin_id, 10, 600000)) return fail(429, 'Too many attempts. Try again later.');
    const row = authRow(s.admin_id);
    if (!(await verifyPw(String(b.current || '').slice(0, 300), row.pw_hash))) return fail(401, 'The current password is wrong.');
    if (!checkSecond(row, b.code).ok) return fail(401, 'That code is not valid.');
    audit(row.display_name, 'backup_codes_regenerated', '', 'ok');
    return { body: { backup_codes: newBackupCodes(s.admin_id) } };
  }, true);

  route('sessions/revoke', (req, b, s) => {
    if (b.all) db.prepare('DELETE FROM admin_sessions WHERE admin_id = ? AND id_hash != ?').run(s.admin_id, s.id_hash);
    else db.prepare('DELETE FROM admin_sessions WHERE admin_id = ? AND substr(id_hash, 1, 16) = ? AND id_hash != ?').run(s.admin_id, String(b.id || ''), s.id_hash);
    return { body: {} };
  }, true);

  route('logout', (req, b, s, res) => {
    db.prepare('DELETE FROM admin_sessions WHERE id_hash = ?').run(s.id_hash);
    clearCookie(req, res);
    audit(s.display_name, 'logout', '', 'ok');
    return { body: {} };
  }, true);

  // Admin actions. They are registered after admins.js, so each one checks for a global admin itself.
  async function requireGlobal(i) {
    const w = await adminActions.whoami({ _user: i._user });
    return !!(w && w.success && w.permissions.includes('*') && w.scope.all);
  }
  const deny = (i, name) => {
    audit(i._user, 'denied', name + ': this action is restricted to global admins', 'denied');
    return { success: false, code: 'forbidden', error: 'this action is restricted to global admins' };
  };

  adminActions.listLocalAuth = async (i) => {
    if (!(await requireGlobal(i))) return deny(i, 'listLocalAuth');
    const rows = db.prepare('SELECT * FROM local_auth').all();
    return {
      success: true, require_mfa: REQUIRE_MFA, lockdown: lockdown(),
      accounts: rows.map((r) => ({
        admin_id: r.admin_id, username: r.username, has_password: !!r.pw_hash, mfa: !!r.totp_enabled,
        setup_pending: !r.pw_hash && !!r.setup_hash && r.setup_expires > now(), locked: r.locked_until > now(),
        sessions: db.prepare('SELECT COUNT(*) AS n FROM admin_sessions WHERE admin_id = ?').get(r.admin_id).n
      }))
    };
  };

  adminActions.createSetupLink = async (i) => {
    if (!(await requireGlobal(i))) return deny(i, 'createSetupLink');
    const id = Number(i.id);
    const a = db.prepare('SELECT display_name FROM admins WHERE id = ?').get(id);
    if (!a) return { success: false, code: 'not_found' };
    const have = db.prepare('SELECT username FROM local_auth WHERE admin_id = ?').get(id);
    const username = have ? have.username : String(i.username || '').trim().toLowerCase();
    if (!USER_RE.test(username)) return { success: false, error: 'the username must be 3 to 32 characters: letters, digits, dot, dash or underscore' };
    let link;
    try { link = issueSetup(id, username, false); } catch (e) { return { success: false, error: 'that username is already taken' }; }
    if (!link) return { success: false, error: 'this admin already has a password. Use reset instead.' };
    audit(i._user, 'create_setup_link', a.display_name, 'ok');
    return { success: true, username, token: link.token, path: link.path, expires_at: link.expires_at };
  };

  adminActions.resetLocalAuth = async (i) => {
    if (!(await requireGlobal(i))) return deny(i, 'resetLocalAuth');
    const id = Number(i.id);
    const a = db.prepare('SELECT display_name FROM admins WHERE id = ?').get(id);
    const have = db.prepare('SELECT username FROM local_auth WHERE admin_id = ?').get(id);
    if (!a || !have) return { success: false, code: 'not_found' };
    const link = issueSetup(id, have.username, true);
    audit(i._user, 'reset_local_auth', a.display_name, 'ok');
    return { success: true, username: have.username, token: link.token, path: link.path, expires_at: link.expires_at };
  };

  adminActions.revokeAdminSessions = async (i) => {
    if (!(await requireGlobal(i))) return deny(i, 'revokeAdminSessions');
    db.prepare('DELETE FROM admin_sessions WHERE admin_id = ?').run(Number(i.id));
    audit(i._user, 'revoke_sessions', 'admin id ' + Number(i.id), 'ok');
    return { success: true };
  };

  const sweep = () => {
    const t = now();
    db.prepare('DELETE FROM admin_sessions WHERE expires_at < ? OR last_seen < ?').run(t, t - idleMs());
    db.prepare('DELETE FROM admin_sessions WHERE admin_id NOT IN (SELECT id FROM admins)').run();
    db.prepare('DELETE FROM local_auth WHERE admin_id NOT IN (SELECT id FROM admins)').run();
    db.prepare('DELETE FROM passkeys WHERE admin_id NOT IN (SELECT id FROM admins)').run();
    for (const [k, v] of tickets) if (v.exp < t) tickets.delete(k);
    for (const [k, v] of hits) if (v.reset < t) hits.delete(k);
  };
  logEnv();
  applyConfig();
  setInterval(applyConfig, 5000).unref();

  // Step-up: sensitive actions need a recent authenticator check on this session.
  try {
    if (!fs.readFileSync(path.join(__dirname, 'server.js'), 'utf8').includes('_session: a.session')) {
      console.error('local sign-in: server.js is missing the step-up edit. Run: node patch-stepup.js');
      process.exit(1);
    }
  } catch (e) { /* server.js is read only for this check */ }
  const READ_OPS = new Set([
    'get_system_info', 'disk_usage', 'list_processes', 'network_info', 'get_service_logs', 'ping_test',
    'installed_software', 'get_security_posture', 'list_services', 'get_event_logs', 'get_connection_history'
  ]);
  const STEP_RULES = {
    revealPassword: true, setPassword: true, setPasswordMany: true, savePassword: true, clearPassword: true,
    runCommand: true, mcp: true, backstage: (i) => !READ_OPS.has(String(i.operation)),
    createInvite: true, deleteDevice: true, setGlobalPolicy: true, setNetwork: true, saveTicketSettings: true, testWebhook: true,
    saveAdmin: true, deleteAdmin: true, createAdminToken: true, revokeAdminToken: true, saveRole: true, deleteRole: true,
    saveAdminSettings: true, createSetupLink: true, resetLocalAuth: true, revokeAdminSessions: true
  };
  const stepupOk = (sid) => {
    const r = db.prepare(`SELECT s.stepup_until, l.totp_enabled FROM admin_sessions s
      LEFT JOIN local_auth l ON l.admin_id = s.admin_id WHERE s.id_hash = ?`).get(sid);
    return !!r && (!r.totp_enabled || r.stepup_until > now());
  };
  for (const name of Object.keys(adminActions)) {
    const need = STEP_RULES[name];
    if (!need) continue;
    const orig = adminActions[name];
    adminActions[name] = async (i) => {
      if (i._session && (need === true || need(i)) && !stepupOk(i._session)) {
        audit(i._user, 'stepup_required', name, 'denied');
        return { success: false, code: 'stepup_required', error: 'Confirm with your authenticator code to continue.' };
      }
      return orig(i);
    };
  }

  try {
    passkeysApi = require('./passkeys')({
      db, now, route, cfg: () => cfg, authRow, getTicket, dropTicket: (k) => tickets.delete(k), finishLogin, recordFailure, isTrusted, ipOk,
      fail, generic, audit, stepupOk, parseJson,
      setStepup: (sid) => {
        const until = now() + cfg.session.stepup_minutes * 60000;
        db.prepare('UPDATE admin_sessions SET stepup_until = ? WHERE id_hash = ?').run(until, sid);
        return until;
      }
    });
  } catch (e) { console.warn('passkeys are off: ' + e.message); }

  try { require('./loginbrand')({ db, route, cfg: () => cfg, parseJson, ipOk }); } catch (e) { console.warn('login branding is off: ' + e.message); }

  let seenReset = (db.prepare("SELECT value FROM auth_control WHERE key = 'reset_limits'").get() || {}).value || '';
  const watchControl = () => {
    const v = (db.prepare("SELECT value FROM auth_control WHERE key = 'reset_limits'").get() || {}).value || '';
    if (v !== seenReset) {
      seenReset = v;
      hits.clear();
      const c = parseJson(v) || {};
      console.log('[auth] console command: ' + (c.action || 'unlock') + ' ' + (c.target || '') + ' by ' + (c.by || 'unknown') + ' at ' + new Date(Number(c.at) || Date.now()).toISOString() + '. Rate limits cleared.');
    }
  };
  setInterval(watchControl, 2000).unref();
  sweep();
  setInterval(sweep, 600000).unref();
  console.log('local sign-in is on (MFA ' + (REQUIRE_MFA ? 'required' : 'optional') + ', QR codes ' + (qr ? 'on' : 'off: npm install qrcode to enable') + ')');
};

module.exports._test = { b32, hotp, totpCheck, hashPw, verifyPw, passwordProblem, loadConfig };

// Server console commands (they work while the server is running, because the lock state lives in the database):
//   node localauth.js list | unlock <username|--all> | reset <username> | check-config
if (require.main === module) {
  const [cmd, arg] = process.argv.slice(2);
  const usage = () => {
    console.error('usage: node localauth.js list\n       node localauth.js unlock <username>|--all\n       node localauth.js reset <username>\n       node localauth.js passkeys-clear <username> [host]\n       node localauth.js check-config');
    process.exit(1);
  };
  if (cmd === 'check-config') {
    const file = path.resolve(process.env.SECURITY_CONFIG || path.join(__dirname, 'security.json'));
    const r = loadConfig(file);
    console.log('file: ' + file + (r.found ? '' : ' (not found, defaults apply)'));
    for (const w of r.warnings) console.log('warning: ' + w);
    const out = Object.assign({}, r.cfg);
    delete out._bl;
    console.log(r.ok ? JSON.stringify(out, null, 2) : 'This file would be rejected and the previous settings kept.');
    process.exit(r.ok ? 0 : 1);
  }
  if (!['list', 'unlock', 'reset', 'passkeys-clear'].includes(cmd)) usage();
  const { DatabaseSync } = require('node:sqlite');
  const db = new DatabaseSync(process.env.DB_PATH || './dashboard.db');
  db.exec('PRAGMA busy_timeout = 5000');
  const { issueSetup } = core(db, () => Date.now());
  let who = 'unknown';
  try { who = require('os').userInfo().username + '@' + require('os').hostname(); } catch (e) { who = 'unknown'; }
  const control = (action, target) => db.prepare("INSERT INTO auth_control (key, value) VALUES ('reset_limits', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value")
    .run(JSON.stringify({ at: Date.now(), action, target, by: who }));
  const note = (action, detail) => {
    try { db.prepare('INSERT INTO audit (at, user, device_id, action, detail, result) VALUES (?,?,?,?,?,?)').run(Date.now(), 'server-console', '', action, detail + ' (run by ' + who + ')', 'ok'); } catch (e) { /* no audit table yet */ }
  };
  if (cmd === 'list') {
    for (const r of db.prepare('SELECT username, pw_hash, totp_enabled, failed, locked_until, (SELECT COUNT(*) FROM passkeys p WHERE p.admin_id = local_auth.admin_id) AS pk FROM local_auth ORDER BY username').all()) {
      const lock = r.locked_until > Date.now() ? 'LOCKED until ' + new Date(r.locked_until).toLocaleString() : 'not locked';
      console.log(r.username + ': ' + (r.pw_hash ? 'password set' : 'no password yet') + ', 2-step ' + (r.totp_enabled ? 'on' : 'off') + ', ' + r.pk + ' passkey(s), ' + r.failed + ' failures, ' + lock);
    }
  } else if (cmd === 'passkeys-clear') {
    if (!arg) usage();
    const host = process.argv[4] ? String(process.argv[4]).toLowerCase() : null;
    const row = db.prepare('SELECT admin_id FROM local_auth WHERE username = ?').get(String(arg).toLowerCase());
    if (!row) { console.error('no such username'); process.exit(1); }
    const r = host ? db.prepare('DELETE FROM passkeys WHERE admin_id = ? AND rp_id = ?').run(row.admin_id, host)
      : db.prepare('DELETE FROM passkeys WHERE admin_id = ?').run(row.admin_id);
    note('passkeys-clear', String(arg) + (host ? ' for ' + host : ' (all)'));
    console.log('Removed ' + r.changes + ' passkey(s) for ' + arg + (host ? ' on ' + host : '') + '. They can sign in with an authenticator code and add new ones.');
  } else if (cmd === 'unlock') {
    const all = arg === '--all';
    if (!arg) usage();
    const r = all ? db.prepare('UPDATE local_auth SET failed = 0, locked_until = 0').run()
      : db.prepare('UPDATE local_auth SET failed = 0, locked_until = 0 WHERE username = ?').run(String(arg).toLowerCase());
    if (!all && r.changes === 0) { console.error('no such username'); process.exit(1); }
    control('unlock', all ? 'all accounts' : String(arg));
    note('unlock', all ? 'all accounts' : String(arg));
    console.log('Unlocked ' + (all ? r.changes + ' account(s)' : arg) + '. A running server picks this up within a couple of seconds. No restart needed.');
  } else {
    if (!arg) usage();
    const row = db.prepare('SELECT admin_id FROM local_auth WHERE username = ?').get(String(arg).toLowerCase());
    if (!row) { console.error('no such username'); process.exit(1); }
    const link = issueSetup(row.admin_id, String(arg).toLowerCase(), true);
    control('reset', String(arg));
    note('reset', String(arg));
    console.log('Password, authenticator and backup codes removed. Open this path on your dashboard (valid until ' + new Date(link.expires_at).toISOString() + '):');
    console.log('/admin/' + link.path);
  }
}
