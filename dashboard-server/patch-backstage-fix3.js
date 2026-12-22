'use strict';
// Run from dashboard-server:  node patch-backstage-fix3.js
// Backstage event logs: level choices named for what the device really returns, plus a filter on the loaded entries.
// Every edit is checked first; if any anchor is missing or a result has a syntax error, nothing is written.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const DATA = {"edits": [{"file": "public/index.html", "op": "replace", "find": "for (const [v, l] of [['', 'Default'], ['error', 'Errors'], ['warning', 'Warnings'], ['all', 'Everything']]) eLevel.append(el('option', { value: v, textContent: l }));", "replace": "for (const [v, l] of [['', 'Errors and warnings'], ['error', 'Errors only'], ['all', 'Everything (with info)']]) eLevel.append(el('option', { value: v, textContent: l }));"}, {"file": "public/index.html", "op": "replace", "find": "  const LEVELS = { 1: ['Critical', 'bad'],", "replace": "  const eShow = el('select', { title: 'Narrow the loaded entries' });\n  for (const [v, l] of [['', 'Any level'], ['2', 'Errors'], ['3', 'Warnings'], ['4', 'Info']]) eShow.append(el('option', { value: v, textContent: l }));\n  const LEVELS = { 1: ['Critical', 'bad'],"}, {"file": "public/index.html", "op": "replace", "find": "  ], { sort: 'time', dir: 'desc' });", "replace": "  ], { sort: 'time', dir: 'desc', pred: (r) => !eShow.value || String(r.level) === eShow.value, extra: eShow });\n  eShow.onchange = () => eList.redraw();"}], "markers": {"public/index.html": "'Errors and warnings'"}};

function syntaxOk(file, text) {
  let code = text;
  if (file.endsWith('.css')) return null;
  if (file.endsWith('.html')) {
    const scripts = [...text.matchAll(/<script>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
    code = scripts[scripts.length - 1] || '';
  }
  const tmp = path.join(os.tmpdir(), 'patch-backstage-fix3-' + process.pid + '.js');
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
    let s = fs.readFileSync(p, 'utf8');
    const crlf = s.includes('\r\n');
    if (crlf) s = s.replace(/\r\n/g, '\n');
    if (s.includes(DATA.markers[file])) { console.log(file + ': already patched'); continue; }
    for (const e of DATA.edits.filter((x) => x.file === file)) {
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
