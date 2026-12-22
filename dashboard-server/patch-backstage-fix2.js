'use strict';
// Run from dashboard-server:  node patch-backstage-fix2.js
// Backstage: table headers show again, and Start/Restart find the argument name the device expects.
// Every edit is checked first; if any anchor is missing or a result has a syntax error, nothing is written.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const DATA = {"edits": [{"file": "public/index.html", "op": "replace", "find": "        th.className = 'sortable';\n", "replace": "        th.className = 'bssort';\n"}, {"file": "public/index.html", "op": "replace", "find": "  // Services\n  const sState = el('select');", "replace": "  const SVC_KEYS = ['service', 'service_name', 'name', 'process_name'];\n  // The device's restart operation wants the service name under a key I could not read, so try the likely ones.\n  // A wrong key only returns \"Invalid service name\" and changes nothing; the one that works is remembered.\n  const svcAction = async (r, verb) => {\n    if (!confirm(verb + ' ' + r.display + ' on ' + devName() + '?')) return null;\n    let order = SVC_KEYS.slice();\n    try {\n      const k = localStorage.getItem('bs_svc_key');\n      if (k && order.includes(k)) order = [k].concat(order.filter((x) => x !== k));\n    } catch (e) { /* no storage */ }\n    let last = null;\n    for (const key of order) {\n      last = await run({ operation: 'restart_service', confirm: true, args: { [key]: r.name } });\n      if (!last) return null;\n      const text = String(last.error || last.output || '');\n      if (last.success && !last.exit_code && !/invalid service name/i.test(text)) {\n        try { localStorage.setItem('bs_svc_key', key); } catch (e) { /* no storage */ }\n        msg(verb + ' ' + r.display + ': done.');\n        return last;\n      }\n      if (!/invalid service name/i.test(text)) break;\n    }\n    const why = String((last && (last.error || last.output)) || '').trim().slice(0, 240) || 'no answer';\n    msg(verb + ' ' + r.display + ' failed: ' + why + ' (tried: ' + order.join(', ') + ')', true);\n    return last;\n  };\n\n  // Services\n  const sState = el('select');"}, {"file": "public/index.html", "op": "replace", "find": "await act({ operation: 'restart_service', process_name: r.name }, 'Restart ' + r.display);", "replace": "await svcAction(r, 'Restart');"}, {"file": "public/index.html", "op": "replace", "find": "await act({ operation: 'restart_service', process_name: r.name }, 'Start ' + r.display);", "replace": "await svcAction(r, 'Start');"}, {"file": "public/app.css", "op": "append", "text": "th.bssort{cursor:pointer;user-select:none;white-space:nowrap}\nth.bssort:hover{color:var(--ink)}\n"}], "markers": {"public/index.html": "bs_svc_key", "public/app.css": "th.bssort"}};

function syntaxOk(file, text) {
  let code = text;
  if (file.endsWith('.css')) return null;
  if (file.endsWith('.html')) {
    const scripts = [...text.matchAll(/<script>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
    code = scripts[scripts.length - 1] || '';
  }
  const tmp = path.join(os.tmpdir(), 'patch-backstage-fix2-' + process.pid + '.js');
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
