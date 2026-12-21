'use strict';
const crypto = require('crypto');

const safeEq = (a, b) => {
  const x = Buffer.from(String(a));
  const y = Buffer.from(String(b));
  return x.length === y.length && crypto.timingSafeEqual(x, y);
};
const b64urlJson = (s) => JSON.parse(Buffer.from(s, 'base64url').toString('utf8'));

function createAuth(env) {
  const mode = String(env.AUTH_MODE || 'token').toLowerCase();
  if (!['token', 'proxy', 'cf-access', 'none'].includes(mode)) throw new Error('Unknown AUTH_MODE: ' + mode);
  const token = env.ADMIN_TOKEN || '';
  const allowToken = mode === 'token' || env.AUTH_ALLOW_TOKEN === 'true';
  if (allowToken && !token) throw new Error('ADMIN_TOKEN is required for AUTH_MODE=token (or when AUTH_ALLOW_TOKEN=true)');

  const proxyHeader = String(env.AUTH_PROXY_HEADER || 'x-forwarded-user').toLowerCase();
  const secretHeader = String(env.AUTH_PROXY_SECRET_HEADER || 'x-proxy-secret').toLowerCase();
  const proxySecret = env.AUTH_PROXY_SECRET || '';
  const allowedUsers = String(env.AUTH_ALLOWED_USERS || '').split(',').map((s) => s.trim().toLowerCase()).filter(Boolean);
  if (mode === 'proxy' && !proxySecret && env.AUTH_PROXY_INSECURE !== 'true') {
    throw new Error('AUTH_MODE=proxy needs AUTH_PROXY_SECRET (or AUTH_PROXY_INSECURE=true if the app is only reachable through the proxy)');
  }

  const team = env.CF_ACCESS_TEAM || '';
  const aud = env.CF_ACCESS_AUD || '';
  if (mode === 'cf-access' && (!team || !aud)) throw new Error('AUTH_MODE=cf-access needs CF_ACCESS_TEAM and CF_ACCESS_AUD');
  const issuer = 'https://' + team + '.cloudflareaccess.com';
  let jwks = { keys: [], at: 0 };

  async function getKeys(force) {
    const age = Date.now() - jwks.at;
    if (jwks.keys.length && (age < 3600000 && !(force && age > 60000))) return jwks.keys;
    const r = await fetch(issuer + '/cdn-cgi/access/certs');
    if (!r.ok) throw new Error('Cloudflare Access key fetch failed: ' + r.status);
    const j = await r.json();
    jwks = { keys: j.keys || [], at: Date.now() };
    return jwks.keys;
  }

  async function checkCf(req) {
    const jwt = req.get('cf-access-jwt-assertion');
    if (!jwt) return null;
    const parts = jwt.split('.');
    if (parts.length !== 3) return null;
    let header;
    let payload;
    try { header = b64urlJson(parts[0]); payload = b64urlJson(parts[1]); } catch (e) { return null; }
    if (header.alg !== 'RS256') return null;
    let jwk = (await getKeys(false)).find((k) => k.kid === header.kid);
    if (!jwk) jwk = (await getKeys(true)).find((k) => k.kid === header.kid);
    if (!jwk) return null;
    const ok = crypto.verify('RSA-SHA256', Buffer.from(parts[0] + '.' + parts[1]),
      crypto.createPublicKey({ key: jwk, format: 'jwk' }), Buffer.from(parts[2], 'base64url'));
    if (!ok) return null;
    const auds = Array.isArray(payload.aud) ? payload.aud : [payload.aud];
    if (!auds.includes(aud) || payload.iss !== issuer) return null;
    if (!payload.exp || payload.exp * 1000 < Date.now()) return null;
    const who = payload.email || payload.common_name || payload.sub || 'cf-access';
    if (allowedUsers.length && !allowedUsers.includes(String(who).toLowerCase())) return null;
    return who;
  }

  function checkProxy(req) {
    const user = req.get(proxyHeader);
    if (!user) return null;
    if (proxySecret && !safeEq(req.get(secretHeader) || '', proxySecret)) return null;
    if (allowedUsers.length && !allowedUsers.includes(user.toLowerCase())) return null;
    return user;
  }

  async function authenticate(req) {
    try {
      if (mode === 'none') return { ok: true, user: 'anonymous' };
      if (allowToken) {
        const h = req.get('authorization') || '';
        if (h.startsWith('Bearer ') && safeEq(h.slice(7), token)) return { ok: true, user: 'token' };
      }
      if (mode === 'proxy') {
        const u = checkProxy(req);
        if (u) return { ok: true, user: u };
      }
      if (mode === 'cf-access') {
        const u = await checkCf(req);
        if (u) return { ok: true, user: u };
      }
    } catch (e) {
      console.error('auth error:', e.message);
    }
    return { ok: false };
  }

  return { mode, authenticate };
}

module.exports = { createAuth };
