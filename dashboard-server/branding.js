'use strict';

// Shared dashboard logo, stored in the database so every admin sees it.
// saveLogo and clearLogo have no rule in admins.js, so only global admins can run them.
module.exports = function install({ db, adminActions, parse, now }) {
  db.exec('CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)');
  const MAX_BYTES = 512 * 1024;
  const fail = (error) => ({ success: false, error });
  const audit = (user, action, detail) => {
    db.prepare('INSERT INTO audit (at, user, device_id, action, detail, result) VALUES (?,?,?,?,?,?)')
      .run(now(), String(user || ''), '', action, String(detail || '').slice(0, 500), 'ok');
  };
  const read = () => {
    const r = db.prepare(`SELECT value FROM settings WHERE key = 'logo'`).get();
    return r ? parse(r.value) : null;
  };

  const CHECKS = {
    'image/png': (b) => b.length > 8 && b[0] === 0x89 && b[1] === 0x50 && b[2] === 0x4e && b[3] === 0x47,
    'image/jpeg': (b) => b.length > 3 && b[0] === 0xff && b[1] === 0xd8,
    'image/gif': (b) => b.toString('latin1', 0, 4) === 'GIF8',
    'image/webp': (b) => b.length > 12 && b.toString('latin1', 0, 4) === 'RIFF' && b.toString('latin1', 8, 12) === 'WEBP',
    'image/svg+xml': (b) => b.toString('utf8').toLowerCase().includes('<svg')
  };

  adminActions.saveLogo = (i) => {
    const url = String(i.data_url || '');
    if (!url.startsWith('data:') || url.length > Math.ceil(MAX_BYTES * 1.4) + 100) return fail('the image is missing or too large (512 KB maximum)');
    const idx = url.indexOf(';base64,');
    if (idx < 0) return fail('the image could not be read');
    const mime = url.slice(5, idx).toLowerCase();
    if (!Object.prototype.hasOwnProperty.call(CHECKS, mime)) return fail('use a PNG, SVG, JPEG, WebP or GIF image');
    const buf = Buffer.from(url.slice(idx + 8), 'base64');
    if (!buf.length || buf.length > MAX_BYTES) return fail('the image is empty or over 512 KB');
    if (!CHECKS[mime](buf)) return fail('the file content does not match its type');
    const rec = { data_url: 'data:' + mime + ';base64,' + buf.toString('base64'), updated_at: now() };
    db.prepare(`INSERT INTO settings (key, value) VALUES ('logo', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value`).run(JSON.stringify(rec));
    audit(i._user, 'save_logo', mime + ', ' + buf.length + ' bytes');
    return { success: true, logo_version: rec.updated_at };
  };

  adminActions.clearLogo = (i) => {
    db.prepare(`DELETE FROM settings WHERE key = 'logo'`).run();
    audit(i._user, 'clear_logo', '');
    return { success: true };
  };

  // admins.js wraps the actions that exist when it loads, so these two are added just after startup.
  // They are read-only and still sit behind the admin sign-in on /admin/api.
  setImmediate(() => {
    const who = adminActions.whoami;
    if (who) {
      adminActions.whoami = async (i) => {
        const r = await who(i);
        if (r && r.success) {
          const l = read();
          r.logo_version = l ? l.updated_at : 0;
        }
        return r;
      };
    }
    adminActions.getLogo = () => {
      const l = read();
      return l ? { success: true, data_url: l.data_url, logo_version: l.updated_at } : { success: true, data_url: '', logo_version: 0 };
    };
  });
};
