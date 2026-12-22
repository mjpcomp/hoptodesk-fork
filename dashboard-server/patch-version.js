'use strict';
// Run from dashboard-server:  node patch-version.js
// Loads version.js at startup and shows the version, plus an update notice, in the sidebar.
// Every edit is checked first; if any anchor is missing or a result has a syntax error, nothing is written.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const DATA = {"edits": [{"file": "server.js", "op": "replace", "find": "require('./policy')(ctx);\n", "replace": "require('./policy')(ctx);\nrequire('./version')(ctx);\n"}, {"file": "public/common.js", "op": "replace", "find": "    return ME;\n", "replace": "    api('getServerInfo').then((si) => {\n      if (!si || !si.success || !si.version) return;\n      const v = String(si.version);\n      const pretty = (x) => x.slice(0, 4) + '-' + x.slice(4, 6) + '-' + x.slice(6, 8) + ' #' + x.slice(8);\n      me.append(el('div', { className: 'note', style: 'margin-top:8px;font-size:11px', title: si.commit ? 'Commit ' + si.commit : '', textContent: 'Version ' + pretty(v) }));\n      const u = si.update;\n      if (u && u.available) {\n        me.append(el('div', { className: 'pill warn', style: 'margin-top:4px', textContent: 'Update available: ' + pretty(String(u.latest)) }));\n        if (!sessionStorage.getItem('update_told')) {\n          sessionStorage.setItem('update_told', '1');\n          msg('A newer dashboard version is available (' + pretty(String(u.latest)) + '). You are on ' + pretty(v) + '.');\n        }\n      }\n    }).catch(() => { /* the version line is optional */ });\n    return ME;\n"}], "markers": {"server.js": "require('./version')", "public/common.js": "si.version"}};

function syntaxOk(file, text) {
  let code = text;
  if (file.endsWith('.css')) return null;
  if (file.endsWith('.html')) {
    const scripts = [...text.matchAll(/<script>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
    code = scripts[scripts.length - 1] || '';
  }
  const tmp = path.join(os.tmpdir(), 'patch-version-' + process.pid + '.js');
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
