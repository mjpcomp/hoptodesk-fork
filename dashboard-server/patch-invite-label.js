'use strict';
// Run from dashboard-server:  node patch-invite-label.js
// Clearer wording for revoked invite codes.
// Every edit is checked first; if any anchor is missing or a result has a syntax error, nothing is written.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const DATA = {"edits": [{"file": "public/enrollment.html", "op": "replace", "find": "    if (c.devices) acts.append(el('button', { className: 'small danger', textContent: 'Revoke and quarantine ' + c.devices, onclick: () => revoke(c, true) }));\n", "replace": "    if (c.devices) acts.append(el('button', { className: 'small danger', textContent: c.status === 'revoked' ? 'Quarantine its ' + c.devices + (c.devices === 1 ? ' device' : ' devices') : 'Revoke and quarantine ' + c.devices, onclick: () => revoke(c, true) }));\n"}, {"file": "public/enrollment.html", "op": "replace", "find": "    ? 'Revoke this code and send the ' + c.devices + ' devices that enrolled with it back to quarantine?'\n", "replace": "    ? (c.status === 'revoked' ? 'Send the ' : 'Revoke this code and send the ') + c.devices + ' devices that enrolled with it back to quarantine?'\n"}, {"file": "public/enrollment.html", "op": "replace", "find": "  if (x.success) msg('Revoked.' + (x.quarantined ? ' ' + x.quarantined + ' devices sent to quarantine.' : '')); else msg('Failed: ' + (x.error || x.code), true);\n", "replace": "  if (x.success) msg((c.status === 'revoked' ? 'Done.' : 'Revoked.') + (x.quarantined ? ' ' + x.quarantined + ' devices sent to quarantine.' : (c.status === 'revoked' ? ' They were already in quarantine.' : ''))); else msg('Failed: ' + (x.error || x.code), true);\n"}], "markers": {"public/enrollment.html": "'Quarantine its '"}};

function syntaxOk(file, text) {
  let code = text;
  if (file.endsWith('.json')) { try { JSON.parse(text); return null; } catch (e) { return file + ': ' + e.message; } }
  if (!file.endsWith('.js') && !file.endsWith('.html')) return null;
  if (file.endsWith('.html')) {
    const scripts = [...text.matchAll(/<script>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
    code = scripts[scripts.length - 1] || '';
  }
  const tmp = path.join(os.tmpdir(), 'patch-invite-label-' + process.pid + '.js');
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
