'use strict';
// Run from dashboard-server:  node patch-hardening2.js
// Audit rows for devices that re-enroll, and a device key that is sent with a ticket must be right.
// Every edit is checked first; if any anchor is missing or a result has a syntax error, nothing is written.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const DATA = {"edits": [{"file": "server.js", "op": "replace", "find": "    if (!existing && MAX_DEVICES > 0) {\n", "replace": "    if (existing && !keyOk) {\n      // An invite code can re-enroll a device that lost its key, so the event is written to the audit log.\n      try {\n        db.prepare('INSERT INTO audit (at, user, device_id, action, detail, result) VALUES (?,?,?,?,?,?)')\n          .run(now(), 'device', id, 'device_reenrolled', 'an existing device registered again with an invite code, its key was replaced', 'ok');\n      } catch (e) { /* the audit table is created by a later module */ }\n    }\n    if (!existing && MAX_DEVICES > 0) {\n"}, {"file": "tickets.js", "op": "replace", "find": "    if (!dev || dev.account_id !== str(i.dashboard_user_id, 64)) return { success: false, error: 'This device is not linked to this dashboard' };\n", "replace": "    if (!dev || dev.account_id !== str(i.dashboard_user_id, 64)) return { success: false, error: 'This device is not linked to this dashboard' };\n    // A device key that is sent must be right. Whether the client sends one is recorded below.\n    const keySent = !!i.device_key;\n    if (keySent && !authDevice(i)) return { success: false, error: 'unauthorized', code: 'device_key_invalid' };\n"}, {"file": "tickets.js", "op": "replace", "find": "    notify('ticket.created', payloadFor(db.prepare('SELECT * FROM tickets WHERE id = ?').get(tid)));\n    return { success: true, ticket_id: tid, ticket_number: tid };\n", "replace": "    audit('device', id, 'ticket_submit', '#' + tid + ' device key ' + (keySent ? 'verified' : 'not sent'), 'ok');\n    notify('ticket.created', payloadFor(db.prepare('SELECT * FROM tickets WHERE id = ?').get(tid)));\n    return { success: true, ticket_id: tid, ticket_number: tid };\n"}], "markers": {"server.js": "device_reenrolled", "tickets.js": "device key ' + (keySent"}};

function syntaxOk(file, text) {
  let code = text;
  if (file.endsWith('.json')) { try { JSON.parse(text); return null; } catch (e) { return file + ': ' + e.message; } }
  if (!file.endsWith('.js') && !file.endsWith('.html')) return null;
  if (file.endsWith('.html')) {
    const scripts = [...text.matchAll(/<script>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
    code = scripts[scripts.length - 1] || '';
  }
  const tmp = path.join(os.tmpdir(), 'patch-hardening2-' + process.pid + '.js');
  fs.writeFileSync(tmp, code);
  const r = spawnSync(process.execPath, ['--check', tmp], { encoding: 'utf8' });
  fs.unlinkSync(tmp);
  return r.status === 0 ? null : r.stderr.split('\n').slice(0, 6).join('\n');
}

const count = (s, f) => s.split(f).length - 1;
const files = [...new Set(DATA.edits.map((e) => e.file))];
const out = [];
try {
  for (const file of files) {
    const p = path.join(__dirname, file);
    let s = fs.existsSync(p) ? fs.readFileSync(p, 'utf8') : '';
    const crlf = s.includes('\r\n');
    if (crlf) s = s.replace(/\r\n/g, '\n');
    if (s.includes(DATA.markers[file])) { console.log(file + ': already patched'); continue; }
    for (const e of DATA.edits.filter((x) => x.file === file)) {
      if (e.op === 'create') { s = e.text; continue; }
      if (e.op === 'append') { s = s.replace(/\n*$/, '\n') + e.text; continue; }
      const f = e.op === 'slice' ? e.from : e.find;
      if (count(s, f) !== 1) throw new Error(file + ': cannot find the place for: ' + f.slice(0, 70) + ' (' + count(s, f) + ' matches)');
      if (e.op === 'replace') { s = s.replace(f, () => e.replace); continue; }
      const a = s.indexOf(e.from);
      const b = s.indexOf(e.to, a + e.from.length);
      if (b < 0 || count(s, e.to) !== 1) throw new Error(file + ': cannot find the end of the section: ' + e.to.slice(0, 70));
      s = s.slice(0, a) + e.replace + s.slice(b);
    }
    const bad = syntaxOk(file, s);
    if (bad) throw new Error(file + ' would have a syntax error:\n' + bad);
    out.push({ p, text: crlf ? s.replace(/\n/g, '\r\n') : s, file });
  }
  for (const o of out) { fs.writeFileSync(o.p, o.text); console.log('patched ' + o.file); }
  if (!out.length) console.log('nothing to do');
} catch (err) {
  console.error('No files were changed.\n' + err.message);
  process.exit(1);
}
