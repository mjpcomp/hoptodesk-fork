'use strict';
const crypto = require('crypto');

const ALPHABET = 'ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789';
const LINK_SAFE = /^[A-Za-z0-9_.~-]{1,64}$/;
const isTrue = (v) => v === true || v === 'true';
const genPassword = () => Array.from({ length: 16 }, () => ALPHABET[crypto.randomInt(ALPHABET.length)]).join('');

// Viewing stored device passwords and setting one password on many devices.
// Loaded after policy.js (which creates device_secrets) and before admins.js (which enforces permissions).
module.exports = function install({ db, nsp, adminActions, now }) {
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
  const audit = (user, deviceId, action, detail, result) => {
    db.prepare('INSERT INTO audit (at, user, device_id, action, detail, result) VALUES (?,?,?,?,?,?)')
      .run(now(), String(user || ''), String(deviceId || ''), action, String(detail || '').slice(0, 500), String(result || ''));
  };
  const sendAll = (id, event, data) => {
    let n = 0;
    for (const s of nsp.sockets.values()) {
      if (s.data && s.data.deviceId === id) { s.emit(event, data); n++; }
    }
    return n > 0;
  };
  const storePassword = (id, pw, status) => db.prepare(`INSERT INTO device_secrets (device_id, password_enc, status, updated_at) VALUES (?,?,?,?)
    ON CONFLICT(device_id) DO UPDATE SET password_enc = excluded.password_enc, status = excluded.status, updated_at = excluded.updated_at`)
    .run(id, enc(pw), status, now());
  const pending = new Map();

  adminActions.revealPassword = (i) => {
    const id = String(i.device_id || '');
    if (!keyBuf()) return { success: false, error: 'SECRET_KEY is not set' };
    const row = db.prepare('SELECT password_enc, status, updated_at FROM device_secrets WHERE device_id = ?').get(id);
    if (!row) return { success: false, code: 'not_found', error: 'no password is stored for this device' };
    let pw;
    try { pw = dec(row.password_enc); } catch (e) { return { success: false, error: 'the stored password could not be decrypted (did SECRET_KEY change?)' }; }
    audit(i._user, id, 'reveal_password', 'viewed the stored password', 'ok');
    return { success: true, password: pw, status: row.status, updated_at: row.updated_at };
  };

  adminActions.setPasswordMany = (i) => {
    const ids = [...new Set((Array.isArray(i.device_ids) ? i.device_ids : []).map((x) => String(x)))];
    if (!ids.length || ids.length > 500) return { success: false, error: 'select between 1 and 500 devices' };
    let pw = i.password ? String(i.password) : '';
    let generated = false;
    if (!pw || isTrue(i.generate)) { pw = genPassword(); generated = true; }
    if (pw.length < 8 || !LINK_SAFE.test(pw)) {
      return { success: false, error: 'password must be 8 to 64 characters: letters, digits and _ . ~ - only' };
    }
    const save = i.save === undefined ? true : isTrue(i.save);
    if (save && !keyBuf()) return { success: false, error: 'SECRET_KEY is not set, so the password cannot be stored (send save=false to push without storing)' };
    const results = ids.map((id) => {
      if (!/^[0-9A-Za-z_.@-]{1,40}$/.test(id) || !db.prepare('SELECT 1 AS x FROM devices WHERE device_id = ?').get(id)) {
        return { device_id: id, ok: false, code: 'not_found' };
      }
      const change_id = crypto.randomBytes(8).toString('hex');
      if (!sendAll(id, 'settings:password', { change_id, password: pw })) return { device_id: id, ok: false, code: 'offline' };
      if (save) {
        if (pending.size > 5000) pending.delete(pending.keys().next().value);
        storePassword(id, pw, 'pending');
        pending.set(change_id, id);
      }
      audit(i._user, id, 'set_password', 'change_id ' + change_id + ' (bulk)', save ? 'pending' : 'sent');
      return { device_id: id, ok: true, change_id };
    });
    const sent = results.filter((r) => r.ok).length;
    audit(i._user, '', 'set_password_bulk', ids.length + ' devices selected, ' + sent + ' sent', 'ok');
    const out = { success: true, results, sent, failed: results.length - sent, saved: save };
    if (generated) out.password = pw;
    return out;
  };

  nsp.on('connection', (socket) => {
    socket.on('settings:password_result', (d) => {
      const cid = d && d.change_id;
      const id = cid && pending.get(cid);
      if (!id) return;
      pending.delete(cid);
      const failed = d.success === false || d.ok === false || !!d.error;
      if (failed) db.prepare('DELETE FROM device_secrets WHERE device_id = ?').run(id);
      else db.prepare("UPDATE device_secrets SET status = 'ok' WHERE device_id = ?").run(id);
    });
  });
};
