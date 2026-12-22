'use strict';
// Local sign-in for the dashboard: username + password, mandatory TOTP (or backup code), server-side sessions.
const crypto = require('crypto');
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

// Setup links and recovery: shared by the server and the command line.
function core(db, now) {
  db.exec(`
    CREATE TABLE IF NOT EXISTS local_auth (
      admin_id INTEGER PRIMARY KEY, username TEXT NOT NULL UNIQUE COLLATE NOCASE, pw_hash TEXT, pw_changed_at INTEGER,
      totp_secret TEXT, totp_enabled INTEGER NOT NULL DEFAULT 0, totp_step INTEGER NOT NULL DEFAULT 0,
      backup_codes TEXT NOT NULL DEFAULT '[]', failed INTEGER NOT NULL DEFAULT 0, locked_until INTEGER NOT NULL DEFAULT 0,
      setup_hash TEXT, setup_expires INTEGER, created_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS admin_sessions (
      id_hash TEXT PRIMARY KEY, admin_id INTEGER NOT NULL, csrf TEXT NOT NULL, created_at INTEGER NOT NULL,
      last_seen INTEGER NOT NULL, expires_at INTEGER NOT NULL, ip TEXT, ua TEXT
    );
  `);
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
  const REQUIRE_MFA = env.AUTH_REQUIRE_MFA !== 'false';
  const IDLE = num(env.SESSION_IDLE_MINUTES, 120) * 60000;
  const ABSOLUTE = num(env.SESSION_MAX_HOURS, 12) * 3600000;
  const TICKET_TTL = 10 * 60000;
  const ISSUER = env.TOTP_ISSUER || 'Device Dashboard';
  const USER_RE = /^[a-z0-9][a-z0-9._-]{2,31}$/;

  let qr = null;
  try { qr = require('qrcode'); } catch (e) { qr = null; }

  const audit = (user, action, detail, result) => {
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
    res.append('Set-Cookie', cookieName(req) + '=' + token + '; Path=/; HttpOnly; SameSite=Strict; Max-Age=' + Math.floor(ABSOLUTE / 1000) + (secure(req) ? '; Secure' : ''));
  };
  const clearCookie = (req, res) => {
    res.append('Set-Cookie', cookieName(req) + '=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0' + (secure(req) ? '; Secure' : ''));
  };

  function createSession(req, res, adminId) {
    const token = rnd(32);
    const csrf = rnd(24);
    const t = now();
    db.prepare('INSERT INTO admin_sessions (id_hash, admin_id, csrf, created_at, last_seen, expires_at, ip, ua) VALUES (?,?,?,?,?,?,?,?)')
      .run(sha(token), adminId, csrf, t, t, t + ABSOLUTE, String(req.ip || ''), String(req.get('user-agent') || '').slice(0, 200));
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
    if (s.expires_at < t || t - s.last_seen > IDLE) {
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
    if (s && safeEq(req.get('x-csrf-token') || '', s.csrf)) return { ok: true, user: s.display_name };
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

  function recordFailure(row, why) {
    const n = row.failed + 1;
    const lock = n >= 5 ? now() + Math.min(15 * 60000, 30000 * 2 ** (n - 5)) : 0;
    db.prepare('UPDATE local_auth SET failed = ?, locked_until = ? WHERE admin_id = ?').run(n, lock, row.admin_id);
    audit(row.display_name, 'login_failed', why + (lock ? ' (locked)' : ''), 'denied');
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
    audit(row.display_name, 'login', 'local sign-in', 'ok');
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
    if (!limit('ip:' + req.ip, 30, 600000)) return fail(429, 'Too many attempts. Try again later.');
    const username = String(b.username || '').trim().toLowerCase();
    if (!limit('user:' + username, 10, 600000)) return fail(429, 'Too many attempts. Try again later.');
    const row = USER_RE.test(username)
      ? db.prepare(`SELECT l.*, a.display_name, a.active FROM local_auth l JOIN admins a ON a.id = l.admin_id WHERE l.username = ?`).get(username)
      : null;
    const have = row && row.pw_hash && row.active;
    const pwOk = await verifyPw(String(b.password || '').slice(0, 300), have ? row.pw_hash : await dummyHash());
    if (!have || !pwOk || row.locked_until > now()) {
      if (have && !(row.locked_until > now())) recordFailure(row, 'bad password');
      else if (!have) audit(username.slice(0, 40), 'login_failed', 'unknown account', 'denied');
      return generic();
    }
    if (row.totp_enabled) {
      const t = newTicket(row.admin_id, 'mfa');
      return t ? { body: { stage: 'mfa', ticket: t } } : fail(503, 'Busy. Try again shortly.');
    }
    if (REQUIRE_MFA) {
      const t = newTicket(row.admin_id, 'enroll');
      return t ? { body: { stage: 'enroll', ticket: t } } : fail(503, 'Busy. Try again shortly.');
    }
    return finishLogin(req, res, row);
  });

  route('mfa', async (req, b, s, res) => {
    if (!limit('mfaip:' + req.ip, 30, 600000)) return fail(429, 'Too many attempts. Try again later.');
    const t = getTicket(b.ticket, 'mfa');
    if (!t) return fail(401, 'Sign-in expired. Start again.');
    const row = authRow(t.v.adminId);
    if (!row || !row.active || row.locked_until > now()) return generic();
    if (++t.v.tries > 5) { tickets.delete(t.k); return fail(401, 'Too many wrong codes. Start again.'); }
    const r = checkSecond(row, b.code);
    if (!r.ok) { recordFailure(row, 'bad second factor'); return fail(401, 'That code is not valid.'); }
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
    if (!limit('mfaip:' + req.ip, 30, 600000)) return fail(429, 'Too many attempts. Try again later.');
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
    if (!limit('ip:' + req.ip, 30, 600000)) return fail(429, 'Too many attempts. Try again later.');
    const row = db.prepare('SELECT username, setup_expires FROM local_auth WHERE setup_hash = ? AND pw_hash IS NULL').get(sha(b.token || ''));
    if (!row || row.setup_expires < now()) return fail(404, 'This setup link is invalid or has expired.');
    return { body: { username: row.username } };
  });

  route('setup', async (req, b) => {
    if (!limit('ip:' + req.ip, 30, 600000)) return fail(429, 'Too many attempts. Try again later.');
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
    db.prepare('DELETE FROM admin_sessions WHERE expires_at < ? OR last_seen < ?').run(t, t - IDLE);
    db.prepare('DELETE FROM admin_sessions WHERE admin_id NOT IN (SELECT id FROM admins)').run();
    db.prepare('DELETE FROM local_auth WHERE admin_id NOT IN (SELECT id FROM admins)').run();
    for (const [k, v] of tickets) if (v.exp < t) tickets.delete(k);
    for (const [k, v] of hits) if (v.reset < t) hits.delete(k);
  };
  sweep();
  setInterval(sweep, 600000).unref();
  console.log('local sign-in is on (MFA ' + (REQUIRE_MFA ? 'required' : 'optional') + ', QR codes ' + (qr ? 'on' : 'off: npm install qrcode to enable') + ')');
};

module.exports._test = { b32, hotp, totpCheck, hashPw, verifyPw, passwordProblem };

// Recovery from the server shell: node localauth.js reset <username>
if (require.main === module) {
  const { DatabaseSync } = require('node:sqlite');
  const [cmd, user] = process.argv.slice(2);
  if (cmd !== 'reset' || !user) {
    console.error('usage: node localauth.js reset <username>');
    process.exit(1);
  }
  const db = new DatabaseSync(process.env.DB_PATH || './dashboard.db');
  const { issueSetup } = core(db, () => Date.now());
  const row = db.prepare('SELECT admin_id FROM local_auth WHERE username = ?').get(user.toLowerCase());
  if (!row) { console.error('no such username'); process.exit(1); }
  const link = issueSetup(row.admin_id, user.toLowerCase(), true);
  console.log('Open this path on your dashboard (valid until ' + new Date(link.expires_at).toISOString() + '):');
  console.log('/admin/' + link.path);
}
