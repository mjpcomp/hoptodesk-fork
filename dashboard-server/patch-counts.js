'use strict';
// Run from dashboard-server:  node patch-counts.js
// Device counts in the sidebar and in the group filter.
// Every edit is checked first; if any anchor is missing or a result has a syntax error, nothing is written.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const DATA = {"edits": [{"file": "devicebulk.js", "op": "replace", "find": "  }\n};\n", "replace": "  }\n\n  // Numbers for the sidebar: devices this admin can see, how many are online, and how many wait for approval.\n  adminActions.getCounts = (i) => {\n    const a = i._admin;\n    const groupsOf = new Map();\n    for (const r of db.prepare('SELECT device_id, group_id FROM device_group_map').all()) {\n      const k = String(r.device_id);\n      if (!groupsOf.has(k)) groupsOf.set(k, []);\n      groupsOf.get(k).push(r.group_id);\n    }\n    let devices = 0;\n    let online = 0;\n    let waiting = 0;\n    for (const r of db.prepare('SELECT device_id FROM devices').all()) {\n      const id = String(r.device_id);\n      const gs = groupsOf.get(id) || [];\n      const q = !!(enrollment && enrollment.isQuarantined(id));\n      let ok;\n      if (q) ok = !!a.reviewer;\n      else if (a.scope.all) ok = true;\n      else ok = gs.length === 0 ? a.scope.ungrouped : gs.some((g) => a.scope.groups.has(g));\n      if (!ok) continue;\n      devices++;\n      if (sockets.has(id)) online++;\n      if (q) waiting++;\n    }\n    return { success: true, devices, online, waiting };\n  };\n};\n"}, {"file": "admins.js", "op": "replace", "find": "    quarantineDevices: { perm: 'policy.assign', kind: 'custom' },\n", "replace": "    quarantineDevices: { perm: 'policy.assign', kind: 'custom' },\n    getCounts: { perm: 'devices.view', kind: 'custom' },\n"}, {"file": "public/common.js", "op": "replace", "find": "      if (n.id === active || (allowed(n.perm) && (!n.reviewer || (ME && ME.success && ME.reviewer)))) nav.append(el('a', { href: n.href, textContent: n.label, className: n.id === active ? 'on' : '' }));\n", "replace": "      if (n.id === active || (allowed(n.perm) && (!n.reviewer || (ME && ME.success && ME.reviewer)))) {\n        const badge = el('span', { id: 'navcount-' + n.id, hidden: true, style: 'margin-left:8px;padding:1px 8px;border-radius:10px;background:rgba(255,255,255,.25);font-size:12px;font-weight:600' });\n        nav.append(el('a', { href: n.href, className: n.id === active ? 'on' : '' }, el('span', { textContent: n.label }), badge));\n      }\n"}, {"file": "public/common.js", "op": "replace", "find": "      checkWaiting();\n      setInterval(checkWaiting, 60000);\n    }\n", "replace": "      checkWaiting();\n      setInterval(checkWaiting, 60000);\n    }\n    const setCount = (id, n, tip, warn) => {\n      const s = document.getElementById('navcount-' + id);\n      if (!s) return;\n      if (n == null) { s.hidden = true; return; }\n      s.textContent = String(n);\n      s.title = tip || '';\n      s.style.background = warn ? '#b45309' : 'rgba(255,255,255,.25)';\n      s.hidden = false;\n    };\n    const refreshCounts = () => {\n      if (!allowed('devices.view')) return null;\n      return api('getCounts').then((r) => {\n        if (!r || !r.success) return;\n        setCount('devices', r.devices, r.online + ' online of ' + r.devices);\n        setCount('enrollment', r.waiting > 0 ? r.waiting : null, r.waiting + ' waiting for approval', true);\n      }).catch(() => { /* the counts are optional */ });\n    };\n    window.refreshNavCounts = refreshCounts;\n    refreshCounts();\n    setInterval(refreshCounts, 30000);\n"}, {"file": "public/enrollment.html", "op": "replace", "find": "async function loadWaiting() {\n  const box = $('#waiting');\n  const r = await api('listQuarantined');\n", "replace": "async function loadWaiting() {\n  const box = $('#waiting');\n  const r = await api('listQuarantined');\n  if (window.refreshNavCounts) window.refreshNavCounts();\n"}, {"file": "public/bulk.js", "op": "replace", "find": "  const finish = () => { selected.clear(); syncSelection(); load(true); };\n", "replace": "  const finish = () => { selected.clear(); syncSelection(); load(true); if (window.refreshNavCounts) window.refreshNavCounts(); };\n"}, {"file": "public/bulk.js", "op": "replace", "find": "  new MutationObserver(hideQuarantineOption).observe(document.body, { childList: true, subtree: true });\n", "replace": "  new MutationObserver(hideQuarantineOption).observe(document.body, { childList: true, subtree: true });\n\n  // The group filter shows how many devices each group holds.\n  const labelCounts = () => {\n    const sel = document.getElementById('gfilter');\n    if (!sel || !Array.isArray(devices)) return;\n    for (const o of sel.options) {\n      let base;\n      let n;\n      if (o.value === '') { base = 'All groups'; n = Math.max(Number(total) || 0, devices.length); }\n      else if (o.value === 'none') { base = 'No group'; n = devices.filter((d) => !(d.groups || []).length).length; }\n      else {\n        const g = groups.find((x) => String(x.id) === o.value);\n        if (!g) continue;\n        base = g.name;\n        n = devices.filter((d) => (d.groups || []).some((x) => String(x.id) === o.value)).length;\n      }\n      const t = base + ' (' + n + ')';\n      if (o.textContent !== t) o.textContent = t;\n    }\n  };\n  new MutationObserver(labelCounts).observe(document.body, { childList: true, subtree: true });\n  labelCounts();\n"}], "markers": {"devicebulk.js": "adminActions.getCounts", "admins.js": "getCounts: {", "public/common.js": "refreshNavCounts", "public/enrollment.html": "window.refreshNavCounts", "public/bulk.js": "labelCounts"}};

function syntaxOk(file, text) {
  let code = text;
  if (file.endsWith('.json')) { try { JSON.parse(text); return null; } catch (e) { return file + ': ' + e.message; } }
  if (!file.endsWith('.js') && !file.endsWith('.html')) return null;
  if (file.endsWith('.html')) {
    const scripts = [...text.matchAll(/<script>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
    code = scripts[scripts.length - 1] || '';
  }
  const tmp = path.join(os.tmpdir(), 'patch-counts-' + process.pid + '.js');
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
