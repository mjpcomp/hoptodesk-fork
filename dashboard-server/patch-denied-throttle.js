'use strict';
// Run from dashboard-server:  node patch-denied-throttle.js
// Stops a page that keeps polling a refused action from filling the audit log with identical denied rows.
// Every edit is checked first; if any anchor is missing or a result has a syntax error, nothing is written.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const DATA = {"edits": [{"file": "admins.js", "op": "replace", "find": "  // Wrap every admin action. An action without a rule is restricted to global admins.\n", "replace": "  // The same refusal repeated by a page that keeps polling is logged once per 10 minutes.\n  const lastDenied = new Map();\n  const noteDenied = (a, name, devId, err) => {\n    const key = a.name + '|' + name + '|' + err + '|' + (devId || '');\n    const t = now();\n    const prev = lastDenied.get(key);\n    if (prev && t - prev < 600000) return;\n    lastDenied.set(key, t);\n    if (lastDenied.size > 2000) {\n      for (const [k, v] of lastDenied) if (t - v >= 600000) lastDenied.delete(k);\n      if (lastDenied.size > 2000) lastDenied.clear();\n    }\n    audit(a.name, devId, 'denied', name + ': ' + err, 'denied');\n  };\n\n  // Wrap every admin action. An action without a rule is restricted to global admins.\n"}, {"file": "admins.js", "op": "replace", "find": "        audit(a.name, i.device_id, 'denied', name + ': ' + err, 'denied');\n", "replace": "        noteDenied(a, name, i.device_id, err);\n"}], "markers": {"admins.js": "const noteDenied"}};

function syntaxOk(file, text) {
  let code = text;
  if (file.endsWith('.json')) { try { JSON.parse(text); return null; } catch (e) { return file + ': ' + e.message; } }
  if (!file.endsWith('.js') && !file.endsWith('.html')) return null;
  if (file.endsWith('.html')) {
    const scripts = [...text.matchAll(/<script>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
    code = scripts[scripts.length - 1] || '';
  }
  const tmp = path.join(os.tmpdir(), 'patch-denied-throttle-' + process.pid + '.js');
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
