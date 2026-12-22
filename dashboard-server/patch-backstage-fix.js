'use strict';
// Run from dashboard-server:  node patch-backstage-fix.js
// Backstage: Start button for stopped services, and failures from the device are reported instead of shown as done.
// Every edit is checked first; if any anchor is missing or a result has a syntax error, nothing is written.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const DATA = {"edits": [{"file": "public/index.html", "op": "replace", "find": "  const act = async (params, verb) => {\n    if (!confirm(verb + ' on ' + devName() + '?')) return null;\n    const r = await run(Object.assign({ confirm: true }, params));\n    if (r) msg(r.success ? verb + ': done.' : verb + ' failed: ' + (r.error || r.code), !r.success);\n    return r;\n  };\n", "replace": "  const act = async (params, verb) => {\n    if (!confirm(verb + ' on ' + devName() + '?')) return null;\n    const r = await run(Object.assign({ confirm: true }, params));\n    if (r) {\n      const bad = !r.success || (r.exit_code != null && Number(r.exit_code) !== 0);\n      const why = (r.error || r.code || String(r.output || '').trim().slice(0, 240) || ('exit code ' + r.exit_code));\n      msg(bad ? verb + ' failed: ' + why : verb + ': done.', bad);\n    }\n    return r;\n  };\n"}, {"file": "public/index.html", "op": "replace", "find": "      if (x && x.success) setTimeout(loaders.procs, 1500);\n", "replace": "      if (x) setTimeout(loaders.procs, 1500);\n"}, {"file": "public/index.html", "op": "replace", "find": "    { label: '', node: (r) => (canWrite && r.state === 'Running' ? el('button', { className: 'small alt', textContent: 'Restart', onclick: async () => {\n      const x = await act({ operation: 'restart_service', process_name: r.name }, 'Restart ' + r.display);\n      if (x && x.success) setTimeout(loaders.svcs, 2500);\n    } }) : '') }\n", "replace": "    { label: '', node: (r) => {\n      if (!canWrite) return '';\n      if (r.state === 'Running') {\n        return el('button', { className: 'small alt', textContent: 'Restart', onclick: async () => {\n          await act({ operation: 'restart_service', process_name: r.name }, 'Restart ' + r.display);\n          setTimeout(loaders.svcs, 2500);\n        } });\n      }\n      if (r.start === 'Disabled') return el('span', { className: 'note', textContent: 'Disabled' });\n      return el('button', { className: 'small alt', textContent: 'Start', title: 'Starts the service (uses the restart operation)', onclick: async () => {\n        await act({ operation: 'restart_service', process_name: r.name }, 'Start ' + r.display);\n        setTimeout(loaders.svcs, 2500);\n      } });\n    } }\n"}], "markers": {"public/index.html": "Starts the service (uses the restart operation)"}};

function syntaxOk(file, text) {
  let code = text;
  if (file.endsWith('.css')) return null;
  if (file.endsWith('.html')) {
    const scripts = [...text.matchAll(/<script>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
    code = scripts[scripts.length - 1] || '';
  }
  const tmp = path.join(os.tmpdir(), 'patch-backstage-fix-' + process.pid + '.js');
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
