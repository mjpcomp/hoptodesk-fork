'use strict';
// Run from dashboard-server:  node patch-quarantine-move.js
// Send to quarantine action, and the quarantine group is no longer a normal move target.
// Every edit is checked first; if any anchor is missing or a result has a syntax error, nothing is written.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const DATA = {"edits": [{"file": "enrollment.js", "op": "replace", "find": "  const baseGroupDelete = baseDeleteGroup;\n", "replace": "  // The quarantine group is entered and left only through \"Send to quarantine\" and Approve, so the plain group actions refuse it.\n  const MSG_GROUP = 'the quarantine group cannot be assigned here. Use \"Send to quarantine\" in the Actions menu.';\n  const MSG_DEVICE = 'that device is in quarantine. Approve it from the New devices page first.';\n  const groupGuard = (i) => {\n    const qid = groupId();\n    const gids = [i.group_id, ...(Array.isArray(i.group_ids) ? i.group_ids : [])].filter((v) => v !== undefined && v !== null && v !== '');\n    if (gids.some((g) => Number(g) === qid)) return MSG_GROUP;\n    const ids = [i.device_id, ...(Array.isArray(i.device_ids) ? i.device_ids : [])].filter((v) => v !== undefined && v !== null && v !== '');\n    if (ids.some((d) => isQuarantined(d))) return MSG_DEVICE;\n    return null;\n  };\n  for (const name of ['addDeviceToGroup', 'removeDeviceFromGroup', 'setDeviceGroup', 'addDevicesToGroup', 'removeDevicesFromGroup']) {\n    const orig = adminActions[name];\n    if (typeof orig !== 'function') continue;\n    adminActions[name] = (i) => {\n      const why = groupGuard(i);\n      return why ? fail(why, { code: 'quarantine_group' }) : orig(i);\n    };\n  }\n\n  const baseListGroups = adminActions.listGroups;\n  if (typeof baseListGroups === 'function') {\n    adminActions.listGroups = async (i) => {\n      const r = await baseListGroups(i);\n      if (r && r.success && Array.isArray(r.groups)) {\n        const q = groupId();\n        r.groups = r.groups.map((g) => (g.id === q ? Object.assign({}, g, { quarantine: true }) : g));\n      }\n      return r;\n    };\n  }\n\n  adminActions.quarantineDevices = (i) => {\n    const a = i._admin;\n    if (!a || !a.reviewer) return fail('only global admins and the named reviewers can send devices to quarantine', { code: 'forbidden' });\n    const ids = [...new Set((Array.isArray(i.device_ids) ? i.device_ids : (i.device_id ? [i.device_id] : [])).map(String))];\n    if (!ids.length || ids.length > 200) return fail('select between 1 and 200 devices');\n    const inScope = (id) => {\n      if (a.scope.all) return true;\n      const gs = db.prepare('SELECT group_id FROM device_group_map WHERE device_id = ?').all(id).map((r) => r.group_id);\n      return gs.length === 0 ? a.scope.ungrouped : gs.some((g) => a.scope.groups.has(g));\n    };\n    for (const id of ids) {\n      if (!db.prepare('SELECT 1 AS x FROM devices WHERE device_id = ?').get(id)) return fail('unknown device ' + id);\n      if (!isQuarantined(id) && !inScope(id)) return fail('device ' + id + ' is outside your scope');\n    }\n    let moved = 0;\n    let already = 0;\n    for (const id of ids) {\n      if (isQuarantined(id)) { already++; continue; }\n      quarantine(id);\n      moved++;\n      audit(i._user, id, 'device_quarantined', 'sent to quarantine by ' + (i._user || 'an admin'), 'ok');\n      notify('device.quarantined', { device: deviceInfo(id), invite: { label: '' }, text: 'Device ' + id + ' was sent to quarantine by ' + (i._user || 'an admin') });\n    }\n    return { success: true, quarantined: moved, already };\n  };\n\n  const baseGroupDelete = baseDeleteGroup;\n"}, {"file": "admins.js", "op": "replace", "find": "    removeDevices: { perm: 'devices.delete', kind: 'custom' },\n", "replace": "    removeDevices: { perm: 'devices.delete', kind: 'custom' },\n    quarantineDevices: { perm: 'policy.assign', kind: 'custom' },\n"}, {"file": "public/index.html", "op": "replace", "find": "  const can = UI.allowed('policy.assign');\n  const mine = dev.groups || [];\n", "replace": "  const can = UI.allowed('policy.assign');\n  const mine = dev.groups || [];\n  const qg = (gid) => !!(groups.find((x) => x.id === gid) || {}).quarantine;\n"}, {"file": "public/index.html", "op": "replace", "find": "    if (can) pill.append(el('b', { textContent: 'x', title: 'Remove from ' + g.name,", "replace": "    if (can && !qg(g.id)) pill.append(el('b', { textContent: 'x', title: 'Remove from ' + g.name,"}, {"file": "public/index.html", "op": "replace", "find": "    const rest = groups.filter((g) => !mine.some((m) => m.id === g.id));\n", "replace": "    const rest = mine.some((m) => qg(m.id)) ? [] : groups.filter((g) => !g.quarantine && !mine.some((m) => m.id === g.id));\n"}, {"file": "public/bulk.js", "op": "replace", "find": "    wake: { label: 'Wake', perm: 'devices.wake' },\n", "replace": "    wake: { label: 'Wake', perm: 'devices.wake' },\n    quarantine: { label: 'Send to quarantine', perm: 'policy.assign', reviewer: true },\n"}, {"file": "public/bulk.js", "op": "replace", "find": "    if (UI.allowed(a.perm)) sel.append(UI.el('option', { value: key, textContent: a.label }));\n", "replace": "    if (!a.reviewer && UI.allowed(a.perm)) sel.append(UI.el('option', { value: key, textContent: a.label }));\n"}, {"file": "public/bulk.js", "op": "replace", "find": "  if (sel.options.length < 2) sel.hidden = true;\n", "replace": "  if (sel.options.length < 2) sel.hidden = true;\n  if (UI.allowed(ACTIONS.quarantine.perm)) {\n    UI.api('getEnrollmentStatus').then((r) => {\n      if (!r || !r.success || !r.reviewer) return;\n      sel.append(UI.el('option', { value: 'quarantine', textContent: ACTIONS.quarantine.label }));\n      sel.hidden = false;\n    }).catch(() => { /* the option is optional */ });\n  }\n"}, {"file": "public/bulk.js", "op": "replace", "find": "    if (key === 'remove') return removeDevicesUi(ids);\n", "replace": "    if (key === 'remove') return removeDevicesUi(ids);\n    if (key === 'quarantine') {\n      if (!confirm('Send these ' + ids.length + ' device(s) to quarantine?\\n\\n' + list(ids) + '\\n\\nThey disappear for everyone except global admins and reviewers, and their groups are saved so you can restore them.')) return;\n      const q = await api('quarantineDevices', { device_ids: ids });\n      if (!q.success) return msg('Could not send them to quarantine: ' + (q.error || q.code), true);\n      msg(q.quarantined + ' device(s) sent to quarantine.' + (q.already ? ' ' + q.already + ' already there.' : ''));\n      return finish();\n    }\n"}, {"file": "public/bulk.js", "op": "replace", "find": "    load(true);\n  };\n})();\n", "replace": "    load(true);\n  };\n\n  // The quarantine group is not offered in any group menu.\n  const hideQuarantineOption = () => {\n    const q = groups.find((g) => g.quarantine);\n    if (!q) return;\n    for (const o of document.querySelectorAll('select.grpsel option')) if (o.value === String(q.id)) o.remove();\n  };\n  new MutationObserver(hideQuarantineOption).observe(document.body, { childList: true, subtree: true });\n})();\n"}], "markers": {"enrollment.js": "quarantineDevices = (i)", "admins.js": "quarantineDevices: {", "public/index.html": "const qg = (gid)", "public/bulk.js": "hideQuarantineOption"}};

function syntaxOk(file, text) {
  let code = text;
  if (file.endsWith('.json')) { try { JSON.parse(text); return null; } catch (e) { return file + ': ' + e.message; } }
  if (!file.endsWith('.js') && !file.endsWith('.html')) return null;
  if (file.endsWith('.html')) {
    const scripts = [...text.matchAll(/<script>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
    code = scripts[scripts.length - 1] || '';
  }
  const tmp = path.join(os.tmpdir(), 'patch-quarantine-move-' + process.pid + '.js');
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
