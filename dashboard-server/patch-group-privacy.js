'use strict';
// Run from dashboard-server:  node patch-group-privacy.js
// Limited admins only see the names of groups in their own scope.
// Every edit is checked first; if any anchor is missing or a result has a syntax error, nothing is written.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const DATA = {"edits": [{"file": "admins.js", "op": "replace", "find": "  // Scoped views of list style results.\n", "replace": "  // A limited admin only learns the names of groups in their own scope, wherever a result lists a device's groups.\n  const scrubGroups = (a, o) => {\n    if (!o || typeof o !== 'object' || a.scope.all) return o;\n    if (Array.isArray(o.groups)) o.groups = o.groups.filter((g) => a.scope.groups.has(Number(g.id)));\n    if (Array.isArray(o.groups) && 'group_name' in o) o.group_name = o.groups.length ? o.groups.map((g) => g.name).join(', ') : null;\n    if (Array.isArray(o.groups) && 'group_id' in o) o.group_id = o.groups.length ? o.groups[0].id : null;\n    return o;\n  };\n  // Scoped views of list style results.\n"}, {"file": "admins.js", "op": "replace", "find": "  const RUN = {\n", "replace": "  const RUN = {\n    scrub: async (orig, i, a) => {\n      const r = await orig(i);\n      if (r && r.success) {\n        scrubGroups(a, r);\n        if (r.device) scrubGroups(a, r.device);\n      }\n      return r;\n    },\n"}, {"file": "admins.js", "op": "replace", "find": "      all = all.filter((d) => deviceAllowed(a, d.device_id));\n", "replace": "      all = all.filter((d) => deviceAllowed(a, d.device_id)).map((d) => scrubGroups(a, d));\n"}, {"file": "admins.js", "op": "replace", "find": "    getDeviceDetails: { perm: 'devices.view', kind: 'device' },\n", "replace": "    getDeviceDetails: { perm: 'devices.view', kind: 'device', run: 'scrub' },\n"}, {"file": "admins.js", "op": "replace", "find": "    getEffectivePolicy: { perm: 'policy.view', kind: 'device' },\n", "replace": "    getEffectivePolicy: { perm: 'policy.view', kind: 'device', run: 'scrub' },\n"}, {"file": "admins.js", "op": "replace", "find": "    setDeviceGroup: { perm: 'policy.assign', kind: 'assign' },\n", "replace": "    setDeviceGroup: { perm: 'policy.assign', kind: 'assign', run: 'scrub' },\n"}, {"file": "admins.js", "op": "replace", "find": "    addDeviceToGroup: { perm: 'policy.assign', kind: 'assign_group' },\n", "replace": "    addDeviceToGroup: { perm: 'policy.assign', kind: 'assign_group', run: 'scrub' },\n"}, {"file": "admins.js", "op": "replace", "find": "    removeDeviceFromGroup: { perm: 'policy.assign', kind: 'assign_group' },\n", "replace": "    removeDeviceFromGroup: { perm: 'policy.assign', kind: 'assign_group', run: 'scrub' },\n"}, {"file": "enrollment.js", "op": "replace", "find": "        const prev = (parse(r.previous_groups) || []).map((g) => ({ id: g, name: groupName(g) })).filter((g) => g.name);\n", "replace": "        const prev = (parse(r.previous_groups) || []).map((g) => ({ id: g, name: groupName(g) })).filter((g) => g.name && (a.scope.all || a.scope.groups.has(g.id)));\n"}], "markers": {"admins.js": "const scrubGroups", "enrollment.js": "g.name && (a.scope.all || a.scope.groups.has(g.id))"}};

function syntaxOk(file, text) {
  let code = text;
  if (file.endsWith('.json')) { try { JSON.parse(text); return null; } catch (e) { return file + ': ' + e.message; } }
  if (!file.endsWith('.js') && !file.endsWith('.html')) return null;
  if (file.endsWith('.html')) {
    const scripts = [...text.matchAll(/<script>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
    code = scripts[scripts.length - 1] || '';
  }
  const tmp = path.join(os.tmpdir(), 'patch-group-privacy-' + process.pid + '.js');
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
