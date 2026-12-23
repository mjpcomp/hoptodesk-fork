'use strict';
// Run from dashboard-server:  node patch-approve-flow.js
// One approve button with an explicit destination and a confirmation.
// Every edit is checked first; if any anchor is missing or a result has a syntax error, nothing is written.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const DATA = {"edits": [{"file": "public/enrollment.html", "op": "replace", "find": "  groupSel.append(el('option', { value: '', textContent: 'No group' }));\n", "replace": "  groupSel.append(el('option', { value: '__pick', textContent: 'Choose where they go...' }), el('option', { value: '__prev', textContent: 'Their previous groups' }), el('option', { value: '', textContent: 'No group' }));\n  groupSel.value = '__pick';\n"}, {"file": "public/enrollment.html", "op": "replace", "find": "    approveBtn.disabled = picked.size === 0;\n", "replace": "    approveBtn.disabled = picked.size === 0 || groupSel.value === '__pick';\n"}, {"file": "public/enrollment.html", "op": "replace", "find": "  approveBtn.onclick = () => approve([...picked], false);\n", "replace": "  groupSel.onchange = () => sync();\n  approveBtn.onclick = () => {\n    const ids = [...picked];\n    const mode = groupSel.value;\n    if (!ids.length || mode === '__pick') return;\n    const devs = ids.map((id) => byId.get(id)).filter(Boolean);\n    const names = (arr) => arr.map((g) => g.name).join(', ');\n    const target = (d) => {\n      if (mode === '__prev') return d.previous_groups.length ? names(d.previous_groups) : 'no group (none saved)';\n      return mode === '' ? 'no group' : groupSel.options[groupSel.selectedIndex].text;\n    };\n    let warn = '';\n    if (mode === '__prev') {\n      const none = devs.filter((d) => !d.previous_groups.length).length;\n      if (none) warn = '\\n\\n' + none + ' of them have no saved groups and will end up with no group.';\n    } else {\n      const lost = devs.filter((d) => d.previous_groups.length);\n      if (lost.length) warn = '\\n\\nWarning: ' + lost.length + ' of them had groups before quarantine, and those will NOT be restored (' + lost.slice(0, 5).map((d) => d.name).join(', ') + (lost.length > 5 ? ', ...' : '') + ').';\n    }\n    const lines = devs.slice(0, 10).map((d) => d.name + ' (' + d.device_id + ') -> ' + target(d));\n    if (!confirm('Approve ' + devs.length + ' device(s)?\\n\\n' + lines.join('\\n') + (devs.length > 10 ? '\\nand ' + (devs.length - 10) + ' more' : '') + warn)) return;\n    approve(ids, mode === '__prev');\n  };\n"}, {"file": "public/enrollment.html", "op": "replace", "find": "groupSel, approveBtn, restoreBtn, selector,", "replace": "groupSel, approveBtn, selector,"}, {"file": "public/enrollment.html", "op": "replace", "find": "    if (d.previous_groups.length) {\n      acts.append(el('button', { className: 'small alt', textContent: 'Restore ' + d.previous_groups.map((g) => g.name).join(', '), onclick: () => approve([d.device_id], true) }), ' ');\n    }\n", "replace": ""}, {"file": "public/enrollment.html", "op": "replace", "find": "    if (d.reenrolled) how.append(' ', pill('warn', 're-enrolled'));\n", "replace": "    if (d.reenrolled) how.append(' ', pill('warn', 're-enrolled'));\n    if (d.previous_groups.length) how.append(el('div', { className: 'note', textContent: 'Saved groups: ' + d.previous_groups.map((g) => g.name).join(', ') }));\n"}], "markers": {"public/enrollment.html": "Choose where they go..."}};

function syntaxOk(file, text) {
  let code = text;
  if (file.endsWith('.json')) { try { JSON.parse(text); return null; } catch (e) { return file + ': ' + e.message; } }
  if (!file.endsWith('.js') && !file.endsWith('.html')) return null;
  if (file.endsWith('.html')) {
    const scripts = [...text.matchAll(/<script>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
    code = scripts[scripts.length - 1] || '';
  }
  const tmp = path.join(os.tmpdir(), 'patch-approve-flow-' + process.pid + '.js');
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
