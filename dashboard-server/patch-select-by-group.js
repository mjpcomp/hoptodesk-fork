'use strict';
// Run from dashboard-server:  node patch-select-by-group.js
// Select waiting devices by the groups they had before quarantine.
// Every edit is checked first; if any anchor is missing or a result has a syntax error, nothing is written.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const DATA = {"edits": [{"file": "public/enrollment.html", "op": "replace", "find": "  for (const [label, n] of codeCounts) selector.append(el('option', { value: 'code:' + label, textContent: 'From code \"' + label + '\" (' + n + ')' }));\n", "replace": "  for (const [label, n] of codeCounts) selector.append(el('option', { value: 'code:' + label, textContent: 'From code \"' + label + '\" (' + n + ')' }));\n  const hadCounts = new Map();\n  const comboCounts = new Map();\n  for (const d of r.devices) {\n    for (const g of d.previous_groups) hadCounts.set(g.name, (hadCounts.get(g.name) || 0) + 1);\n    const combo = d.previous_groups.map((g) => g.name).sort().join(' + ');\n    if (combo) comboCounts.set(combo, (comboCounts.get(combo) || 0) + 1);\n  }\n  const noSaved = r.devices.filter((d) => !d.previous_groups.length).length;\n  if (hadCounts.size) {\n    const had = el('optgroup', { label: 'Had this group before quarantine' });\n    for (const [name, n] of [...hadCounts].sort()) had.append(el('option', { value: 'had:' + name, textContent: name + ' (' + n + ')' }));\n    selector.append(had);\n    const exact = el('optgroup', { label: 'Had exactly these groups' });\n    for (const [name, n] of [...comboCounts].sort()) exact.append(el('option', { value: 'exact:' + name, textContent: name + ' (' + n + ')' }));\n    selector.append(exact);\n  }\n  if (noSaved) selector.append(el('option', { value: 'nosaved', textContent: 'Devices with no saved groups (' + noSaved + ')' }));\n"}, {"file": "public/enrollment.html", "op": "replace", "find": "      const hit = v === 'all' || (v === 'prev' && x.d.previous_groups.length > 0) || (v.startsWith('code:') && (x.d.invite_label || 'Unknown code') === v.slice(5));\n", "replace": "      const saved = x.d.previous_groups.map((g) => g.name);\n      const hit = v === 'all' || (v === 'prev' && saved.length > 0) || (v === 'nosaved' && saved.length === 0) ||\n        (v.startsWith('code:') && (x.d.invite_label || 'Unknown code') === v.slice(5)) ||\n        (v.startsWith('had:') && saved.includes(v.slice(4))) ||\n        (v.startsWith('exact:') && saved.slice().sort().join(' + ') === v.slice(6));\n"}], "markers": {"public/enrollment.html": "Had exactly these groups"}};

function syntaxOk(file, text) {
  let code = text;
  if (file.endsWith('.json')) { try { JSON.parse(text); return null; } catch (e) { return file + ': ' + e.message; } }
  if (!file.endsWith('.js') && !file.endsWith('.html')) return null;
  if (file.endsWith('.html')) {
    const scripts = [...text.matchAll(/<script>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
    code = scripts[scripts.length - 1] || '';
  }
  const tmp = path.join(os.tmpdir(), 'patch-select-by-group-' + process.pid + '.js');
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
