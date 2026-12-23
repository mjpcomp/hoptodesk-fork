'use strict';
// Run from dashboard-server:  node patch-live-refresh.js
// Live refresh: counts every 15 s, the New devices list, and a reload prompt when access changes.
// Every edit is checked first; if any anchor is missing or a result has a syntax error, nothing is written.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const DATA = {"edits": [{"file": "public/common.js", "op": "replace", "find": "    window.refreshNavCounts = refreshCounts;\n    refreshCounts();\n    setInterval(refreshCounts, 30000);\n", "replace": "    window.refreshNavCounts = refreshCounts;\n    refreshCounts();\n    setInterval(refreshCounts, 15000);\n    document.addEventListener('visibilitychange', () => { if (!document.hidden) refreshCounts(); });\n    // When an admin changes this account's role, scope or reviewer status, offer a reload instead of leaving a stale menu.\n    const accessKey = (m) => JSON.stringify([m && m.role, m && m.reviewer, m && m.permissions, m && m.scope]);\n    const accessAtLoad = accessKey(ME);\n    const accessBanner = el('div', { hidden: true, textContent: 'Your access was changed. Click to reload this page.', style: 'padding:12px 22px;font-size:15px;font-weight:600;color:#fff;background:#1d4ed8;cursor:pointer' });\n    accessBanner.onclick = () => location.reload();\n    contentBox.insertBefore(accessBanner, contentBox.firstChild);\n    setInterval(() => api('whoami').then((m) => { if (m && m.success && accessKey(m) !== accessAtLoad) accessBanner.hidden = false; }).catch(() => { /* try again next time */ }), 60000);\n"}, {"file": "public/enrollment.html", "op": "replace", "find": "const SAFE_ID = /^[0-9A-Za-z_.@-]{1,40}$/;\n", "replace": "const SAFE_ID = /^[0-9A-Za-z_.@-]{1,40}$/;\nlet waitingSelected = 0;\n"}, {"file": "public/enrollment.html", "op": "replace", "find": "  const picked = new Set();\n", "replace": "  const picked = new Set();\n  waitingSelected = 0;\n"}, {"file": "public/enrollment.html", "op": "replace", "find": "  const sync = () => {\n    approveBtn.disabled = picked.size === 0;\n", "replace": "  const sync = () => {\n    waitingSelected = picked.size;\n    approveBtn.disabled = picked.size === 0;\n"}, {"file": "public/enrollment.html", "op": "replace", "find": "  show('waiting');\n})();\n", "replace": "  show('waiting');\n  // New devices appear without a reload, unless the admin has started ticking some.\n  setInterval(() => { if (!document.hidden && !$('#waiting').hidden && !waitingSelected) loadWaiting(); }, 15000);\n})();\n"}], "markers": {"public/common.js": "accessAtLoad", "public/enrollment.html": "waitingSelected"}};

function syntaxOk(file, text) {
  let code = text;
  if (file.endsWith('.json')) { try { JSON.parse(text); return null; } catch (e) { return file + ': ' + e.message; } }
  if (!file.endsWith('.js') && !file.endsWith('.html')) return null;
  if (file.endsWith('.html')) {
    const scripts = [...text.matchAll(/<script>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
    code = scripts[scripts.length - 1] || '';
  }
  const tmp = path.join(os.tmpdir(), 'patch-live-refresh-' + process.pid + '.js');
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
