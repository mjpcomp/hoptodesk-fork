'use strict';
// Passkeys and security keys (WebAuthn) as a second factor. Needs: npm install @simplewebauthn/server
const net = require('net');

module.exports = function install(api) {
  const { db, now, route, cfg, authRow, getTicket, dropTicket, finishLogin, recordFailure, isTrusted, ipOk, fail, generic, audit, stepupOk, setStepup, parseJson } = api;

  let lib = null;
  const getLib = async () => {
    if (!lib) lib = await import('@simplewebauthn/server');
    return lib;
  };
  const noLib = () => fail(501, 'Passkeys are not installed on this server. Run: npm install @simplewebauthn/server');
  const challenges = new Map();
  const CH_TTL = 5 * 60000;
  let warned = false;

  // Which relying party (domain) this request belongs to.
  function rpOf(req) {
    const c = cfg().webauthn;
    let u;
    try { u = new URL(req.get('origin') || ''); } catch (e) { return null; }
    const host = u.hostname;
    if (host === 'localhost' && c.allow_localhost) return { rpID: 'localhost', origins: [u.origin], name: c.rp_name };
    if (c.rp_id) return { rpID: c.rp_id, origins: c.origins.length ? c.origins : ['https://' + c.rp_id], name: c.rp_name };
    if (net.isIP(host.replace(/^\[|\]$/g, ''))) return null;
    if (!warned) {
      warned = true;
      console.warn('[passkeys] webauthn.rp_id is not set, so passkeys are tied to the address you browse to (' + host + '). Set it in security.json before real use.');
    }
    return { rpID: host, origins: [u.origin], name: c.rp_name };
  }
  const count = (adminId, req) => {
    const rp = rpOf(req);
    return rp ? db.prepare('SELECT COUNT(*) AS n FROM passkeys WHERE admin_id = ? AND rp_id = ?').get(adminId, rp.rpID).n : 0;
  };
  const credsFor = (adminId, rpID) => db.prepare('SELECT * FROM passkeys WHERE admin_id = ? AND rp_id = ?').all(adminId, rpID);
  const stepupNeeded = () => fail(403, 'Confirm with your authenticator code to continue.', { code: 'stepup_required' });
  const takeChallenge = (key) => {
    const c = challenges.get(key);
    challenges.delete(key);
    return c && c.exp > now() ? c : null;
  };
  const hostErr = () => fail(400, 'Passkeys need a hostname such as localhost or your dashboard domain, not an IP address.');

  route('passkey/status', async (req, b, s) => {
    let available = true;
    try { await getLib(); } catch (e) { available = false; }
    const rp = rpOf(req);
    return { body: { available, rp_id: rp ? rp.rpID : null, count: rp ? count(s.admin_id, req) : 0, totp_fallback: cfg().webauthn.allow_totp_fallback } };
  }, 'read');

  route('passkey/list', (req, b, s) => {
    const rp = rpOf(req);
    const rows = db.prepare('SELECT id, rp_id, transports, device_type, backed_up, name, created_at, last_used FROM passkeys WHERE admin_id = ? ORDER BY created_at').all(s.admin_id);
    return {
      body: {
        here: rp ? rp.rpID : null,
        passkeys: rows.map((r) => ({
          id: r.id, rp_id: r.rp_id, name: r.name, device_type: r.device_type, backed_up: !!r.backed_up,
          transports: parseJson(r.transports) || [], created_at: r.created_at, last_used: r.last_used
        }))
      }
    };
  }, 'read');

  route('passkey/register/options', async (req, b, s) => {
    const rp = rpOf(req);
    if (!rp) return hostErr();
    if (!stepupOk(s.id_hash)) return stepupNeeded();
    let swa;
    try { swa = await getLib(); } catch (e) { return noLib(); }
    const row = authRow(s.admin_id);
    const existing = credsFor(s.admin_id, rp.rpID);
    const options = await swa.generateRegistrationOptions({
      rpName: rp.name, rpID: rp.rpID, userName: row.username, userDisplayName: s.display_name,
      userID: new TextEncoder().encode('htd-admin-' + s.admin_id),
      attestationType: 'none', timeout: 120000,
      supportedAlgorithmIDs: [-7, -257],
      excludeCredentials: existing.map((c) => ({ id: c.id, transports: parseJson(c.transports) || undefined })),
      authenticatorSelection: { residentKey: 'discouraged', userVerification: 'required' }
    });
    challenges.set('reg:' + s.id_hash, { challenge: options.challenge, rpID: rp.rpID, exp: now() + CH_TTL });
    return { body: { options } };
  }, true);

  route('passkey/register/verify', async (req, b, s) => {
    const rp = rpOf(req);
    if (!rp) return hostErr();
    if (!stepupOk(s.id_hash)) return stepupNeeded();
    let swa;
    try { swa = await getLib(); } catch (e) { return noLib(); }
    const ch = takeChallenge('reg:' + s.id_hash);
    if (!ch || ch.rpID !== rp.rpID) return fail(400, 'The registration expired. Start again.');
    let v;
    try {
      v = await swa.verifyRegistrationResponse({
        response: b.response, expectedChallenge: ch.challenge, expectedOrigin: rp.origins, expectedRPID: rp.rpID, requireUserVerification: true, supportedAlgorithmIDs: [-7, -257]
      });
    } catch (e) {
      console.warn('[passkeys] registration failed: ' + e.message);
      return fail(400, 'That passkey could not be verified.');
    }
    if (!v.verified || !v.registrationInfo) return fail(400, 'That passkey could not be verified.');
    const info = v.registrationInfo;
    const cred = info.credential;
    if (cfg().webauthn.require_device_bound && info.credentialDeviceType !== 'singleDevice') {
      return fail(400, 'This server only accepts device-bound keys. Use a security key or an authenticator that does not sync.');
    }
    const name = String((b.name || '')).trim().slice(0, 40) || 'Passkey ' + new Date().toLocaleDateString();
    try {
      db.prepare(`INSERT INTO passkeys (id, admin_id, rp_id, public_key, counter, transports, device_type, backed_up, name, created_at)
        VALUES (?,?,?,?,?,?,?,?,?,?)`).run(cred.id, s.admin_id, rp.rpID, cred.publicKey, cred.counter || 0, JSON.stringify(cred.transports || []),
        info.credentialDeviceType, info.credentialBackedUp ? 1 : 0, name, now());
    } catch (e) { return fail(400, 'That passkey is already registered.'); }
    audit(s.display_name, 'passkey_added', name + ' (' + info.credentialDeviceType + ') for ' + rp.rpID + ' from ' + req.ip, 'ok');
    return { body: { name, device_type: info.credentialDeviceType } };
  }, true);

  route('passkey/remove', (req, b, s) => {
    if (!stepupOk(s.id_hash)) return stepupNeeded();
    const row = db.prepare('SELECT * FROM passkeys WHERE id = ? AND admin_id = ?').get(String(b.id || ''), s.admin_id);
    if (!row) return fail(404, 'Not found.');
    const left = db.prepare('SELECT COUNT(*) AS n FROM passkeys WHERE admin_id = ? AND rp_id = ?').get(s.admin_id, row.rp_id).n;
    if (!cfg().webauthn.allow_totp_fallback && left <= 1) return fail(400, 'This is your last passkey for that address and authenticator codes are switched off. Add another first.');
    db.prepare('DELETE FROM passkeys WHERE id = ? AND admin_id = ?').run(row.id, s.admin_id);
    audit(s.display_name, 'passkey_removed', row.name + ' for ' + row.rp_id + ' from ' + req.ip, 'ok');
    return { body: {} };
  }, true);

  // Second step of sign-in.
  route('passkey/auth/options', async (req, b) => {
    if (!ipOk(req, 'mfaip:')) return fail(429, 'Too many attempts. Try again later.');
    const t = getTicket(b.ticket, 'mfa');
    if (!t) return fail(401, 'Sign-in expired. Start again.');
    const rp = rpOf(req);
    if (!rp) return hostErr();
    let swa;
    try { swa = await getLib(); } catch (e) { return noLib(); }
    const creds = credsFor(t.v.adminId, rp.rpID);
    if (!creds.length) return fail(400, 'No passkey is registered for this address.');
    const options = await swa.generateAuthenticationOptions({
      rpID: rp.rpID, userVerification: 'required', timeout: 120000,
      allowCredentials: creds.map((c) => ({ id: c.id, transports: parseJson(c.transports) || undefined }))
    });
    t.v.challenge = options.challenge;
    t.v.chRp = rp.rpID;
    return { body: { options } };
  });

  route('passkey/auth/verify', async (req, b, s, res) => {
    if (!ipOk(req, 'mfaip:')) return fail(429, 'Too many attempts. Try again later.');
    const t = getTicket(b.ticket, 'mfa');
    if (!t || !t.v.challenge) return fail(401, 'Sign-in expired. Start again.');
    const row = authRow(t.v.adminId);
    const trusted = isTrusted(req.ip);
    if (!row || !row.active || (row.locked_until > now() && !trusted)) return generic();
    if (++t.v.tries > 8) { dropTicket(t.k); return fail(401, 'Too many attempts. Start again.'); }
    const rp = rpOf(req);
    const challenge = t.v.challenge;
    t.v.challenge = null;
    if (!rp || rp.rpID !== t.v.chRp) return fail(400, 'Start again from this address.');
    let swa;
    try { swa = await getLib(); } catch (e) { return noLib(); }
    const failed = (why) => {
      if (trusted) audit(row.display_name, 'login_failed', why + ' from allowed address ' + req.ip + ' (not counted)', 'denied');
      else recordFailure(row, why, req.ip);
      return fail(401, 'The passkey check failed.');
    };
    const cred = db.prepare('SELECT * FROM passkeys WHERE id = ? AND admin_id = ? AND rp_id = ?').get(String((b.response && b.response.id) || ''), row.admin_id, rp.rpID);
    if (!cred) return failed('unknown passkey');
    let v;
    try {
      v = await swa.verifyAuthenticationResponse({
        response: b.response, expectedChallenge: challenge, expectedOrigin: rp.origins, expectedRPID: rp.rpID, requireUserVerification: true,
        credential: { id: cred.id, publicKey: new Uint8Array(cred.public_key), counter: cred.counter, transports: parseJson(cred.transports) || undefined }
      });
    } catch (e) {
      console.warn('[passkeys] sign-in check failed: ' + e.message);
      return failed('bad passkey response');
    }
    if (!v.verified) return failed('passkey not verified');
    db.prepare('UPDATE passkeys SET counter = ?, last_used = ? WHERE id = ?').run(v.authenticationInfo.newCounter, now(), cred.id);
    dropTicket(t.k);
    audit(row.display_name, 'passkey_login', cred.name + ' from ' + req.ip, 'ok');
    return finishLogin(req, res, row, { passkey: true });
  });

  // Step-up with a passkey.
  route('passkey/stepup/options', async (req, b, s) => {
    const rp = rpOf(req);
    if (!rp) return hostErr();
    let swa;
    try { swa = await getLib(); } catch (e) { return noLib(); }
    const creds = credsFor(s.admin_id, rp.rpID);
    if (!creds.length) return fail(400, 'No passkey is registered for this address.');
    const options = await swa.generateAuthenticationOptions({
      rpID: rp.rpID, userVerification: 'required', timeout: 120000,
      allowCredentials: creds.map((c) => ({ id: c.id, transports: parseJson(c.transports) || undefined }))
    });
    challenges.set('step:' + s.id_hash, { challenge: options.challenge, rpID: rp.rpID, exp: now() + CH_TTL });
    return { body: { options } };
  }, true);

  route('passkey/stepup/verify', async (req, b, s) => {
    if (!ipOk(req, 'mfaip:')) return fail(429, 'Too many attempts. Try again later.');
    const row = authRow(s.admin_id);
    const trusted = isTrusted(req.ip);
    if (row.locked_until > now() && !trusted) return generic();
    const rp = rpOf(req);
    const ch = takeChallenge('step:' + s.id_hash);
    if (!rp || !ch || ch.rpID !== rp.rpID) return fail(400, 'Start again.');
    let swa;
    try { swa = await getLib(); } catch (e) { return noLib(); }
    const failed = (why) => {
      if (trusted) audit(row.display_name, 'login_failed', why + ' from allowed address ' + req.ip + ' (not counted)', 'denied');
      else recordFailure(row, why, req.ip);
      return fail(401, 'The passkey check failed.');
    };
    const cred = db.prepare('SELECT * FROM passkeys WHERE id = ? AND admin_id = ? AND rp_id = ?').get(String((b.response && b.response.id) || ''), s.admin_id, rp.rpID);
    if (!cred) return failed('unknown passkey (step-up)');
    let v;
    try {
      v = await swa.verifyAuthenticationResponse({
        response: b.response, expectedChallenge: ch.challenge, expectedOrigin: rp.origins, expectedRPID: rp.rpID, requireUserVerification: true,
        credential: { id: cred.id, publicKey: new Uint8Array(cred.public_key), counter: cred.counter, transports: parseJson(cred.transports) || undefined }
      });
    } catch (e) {
      console.warn('[passkeys] step-up check failed: ' + e.message);
      return failed('bad passkey response (step-up)');
    }
    if (!v.verified) return failed('passkey not verified (step-up)');
    db.prepare('UPDATE passkeys SET counter = ?, last_used = ? WHERE id = ?').run(v.authenticationInfo.newCounter, now(), cred.id);
    const until = setStepup(s.id_hash);
    audit(row.display_name, 'stepup', 'passkey ' + cred.name + ' from ' + req.ip, 'ok');
    return { body: { until } };
  }, true);

  return { count };
};
