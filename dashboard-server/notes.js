'use strict';

// Per-device notes and tags. Loaded after policy.js and before admins.js, which enforces the devices.notes permission.
module.exports = function install(ctx) {
  const { db, adminActions, now } = ctx;
  db.exec('CREATE TABLE IF NOT EXISTS device_notes (device_id TEXT PRIMARY KEY, note TEXT NOT NULL, updated_by TEXT, updated_at INTEGER NOT NULL)');
  db.exec('CREATE TABLE IF NOT EXISTS device_tags (device_id TEXT PRIMARY KEY, tags TEXT NOT NULL)');

  const audit = (user, deviceId, action, detail, result) => {
    db.prepare('INSERT INTO audit (at, user, device_id, action, detail, result) VALUES (?,?,?,?,?,?)')
      .run(now(), String(user || ''), String(deviceId || ''), action, String(detail || '').slice(0, 500), String(result || ''));
  };
  const parseTags = (s) => {
    try { const v = JSON.parse(s); return Array.isArray(v) ? v.map(String) : []; } catch (e) { return []; }
  };
  const tagMap = () => new Map(db.prepare('SELECT device_id, tags FROM device_tags').all().map((x) => [x.device_id, parseTags(x.tags)]));

  const baseGetDevices = adminActions.getDevices;
  adminActions.getDevices = async (i) => {
    const r = await baseGetDevices(i);
    if (!r.success) return r;
    const notes = new Map(db.prepare('SELECT device_id, note FROM device_notes').all().map((x) => [x.device_id, x.note]));
    const tags = tagMap();
    for (const d of r.devices) {
      d.note = (notes.get(d.device_id) || '').slice(0, 200);
      d.tags = tags.get(d.device_id) || [];
    }
    return r;
  };

  const baseDetails = adminActions.getDeviceDetails;
  adminActions.getDeviceDetails = async (i) => {
    const r = await baseDetails(i);
    if (!r.success) return r;
    const id = String(i.device_id || '');
    const n = db.prepare('SELECT note, updated_by, updated_at FROM device_notes WHERE device_id = ?').get(id);
    const t = db.prepare('SELECT tags FROM device_tags WHERE device_id = ?').get(id);
    r.device.note = n ? n.note : '';
    r.device.note_by = n ? n.updated_by : '';
    r.device.note_at = n ? n.updated_at : null;
    r.device.tags = t ? parseTags(t.tags) : [];
    return r;
  };

  // Saves the note, the tags, or both. A field that is not sent is left alone.
  adminActions.saveNote = (i) => {
    const id = String(i.device_id || '');
    if (!db.prepare('SELECT 1 AS x FROM devices WHERE device_id = ?').get(id)) return { success: false, code: 'not_found' };
    const out = { success: true };
    if (i.note !== undefined) {
      const note = String(i.note == null ? '' : i.note).slice(0, 4000);
      if (!note.trim()) {
        db.prepare('DELETE FROM device_notes WHERE device_id = ?').run(id);
      } else {
        db.prepare(`INSERT INTO device_notes (device_id, note, updated_by, updated_at) VALUES (?,?,?,?)
          ON CONFLICT(device_id) DO UPDATE SET note = excluded.note, updated_by = excluded.updated_by, updated_at = excluded.updated_at`)
          .run(id, note, String(i._user || ''), now());
      }
      audit(i._user, id, 'save_note', note.length + ' characters', 'ok');
      out.updated_by = String(i._user || '');
      out.updated_at = now();
    }
    if (i.tags !== undefined) {
      const raw = Array.isArray(i.tags) ? i.tags : [];
      const tags = [...new Set(raw.map((t) => String(t).split(' ').filter(Boolean).join(' ').slice(0, 30)).filter(Boolean))].slice(0, 20);
      if (!tags.length) db.prepare('DELETE FROM device_tags WHERE device_id = ?').run(id);
      else db.prepare('INSERT INTO device_tags (device_id, tags) VALUES (?,?) ON CONFLICT(device_id) DO UPDATE SET tags = excluded.tags').run(id, JSON.stringify(tags));
      audit(i._user, id, 'save_tags', tags.join(', '), 'ok');
      out.tags = tags;
    }
    return out;
  };

  // The shared logo lives in branding.js. It is loaded from here so it is installed before admins.js wraps the actions.
  require('./branding')(ctx);
};
