'use strict';

// Per-device notes. Loaded after policy.js and before admins.js, which enforces the devices.notes permission.
module.exports = function install({ db, adminActions, now }) {
  db.exec('CREATE TABLE IF NOT EXISTS device_notes (device_id TEXT PRIMARY KEY, note TEXT NOT NULL, updated_by TEXT, updated_at INTEGER NOT NULL)');

  const audit = (user, deviceId, action, detail, result) => {
    db.prepare('INSERT INTO audit (at, user, device_id, action, detail, result) VALUES (?,?,?,?,?,?)')
      .run(now(), String(user || ''), String(deviceId || ''), action, String(detail || '').slice(0, 500), String(result || ''));
  };

  const baseGetDevices = adminActions.getDevices;
  adminActions.getDevices = async (i) => {
    const r = await baseGetDevices(i);
    if (!r.success) return r;
    const notes = new Map(db.prepare('SELECT device_id, note FROM device_notes').all().map((x) => [x.device_id, x.note]));
    for (const d of r.devices) d.note = (notes.get(d.device_id) || '').slice(0, 200);
    return r;
  };

  const baseDetails = adminActions.getDeviceDetails;
  adminActions.getDeviceDetails = async (i) => {
    const r = await baseDetails(i);
    if (!r.success) return r;
    const n = db.prepare('SELECT note, updated_by, updated_at FROM device_notes WHERE device_id = ?').get(String(i.device_id || ''));
    r.device.note = n ? n.note : '';
    r.device.note_by = n ? n.updated_by : '';
    r.device.note_at = n ? n.updated_at : null;
    return r;
  };

  adminActions.saveNote = (i) => {
    const id = String(i.device_id || '');
    if (!db.prepare('SELECT 1 AS x FROM devices WHERE device_id = ?').get(id)) return { success: false, code: 'not_found' };
    const note = String(i.note == null ? '' : i.note).slice(0, 4000);
    if (!note.trim()) {
      db.prepare('DELETE FROM device_notes WHERE device_id = ?').run(id);
    } else {
      db.prepare(`INSERT INTO device_notes (device_id, note, updated_by, updated_at) VALUES (?,?,?,?)
        ON CONFLICT(device_id) DO UPDATE SET note = excluded.note, updated_by = excluded.updated_by, updated_at = excluded.updated_at`)
        .run(id, note, String(i._user || ''), now());
    }
    audit(i._user, id, 'save_note', note.length + ' characters', 'ok');
    return { success: true, updated_by: String(i._user || ''), updated_at: now() };
  };
};
