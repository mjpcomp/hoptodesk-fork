'use strict';
// Run from dashboard-server:  node patch-audit.js
// Backstage event logs: level choices named for what the device really returns, plus a filter on the loaded entries.
// Every edit is checked first; if any anchor is missing or a result has a syntax error, nothing is written.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const DATA = {"edits": [{"file": "server.js", "op": "replace", "find": "require('./version')(ctx);\n", "replace": "require('./version')(ctx);\nconst auditkeeper = require('./auditkeeper')(ctx);\n"}, {"file": "server.js", "op": "replace", "find": "require('./admins')(ctx);\n", "replace": "require('./admins')(ctx);\nauditkeeper.guard();\n"}, {"file": "admins.js", "op": "replace", "find": "    getPolicySchema: { open: true },\n", "replace": "    getPolicySchema: { open: true },\n    getAuditStatus: { open: true },\n    recordTerminal: { perm: 'remote.connect', kind: 'device' },\n"}, {"file": "public/common.js", "op": "replace", "find": "}).catch(() => { /* the version line is optional */ });", "replace": "}).catch(() => { /* the version line is optional */ });\n    const auditBanner = el('div', { id: 'auditbanner', hidden: true, style: 'padding:18px 22px;font-size:18px;font-weight:700;line-height:1.4;color:#fff;border-bottom:4px solid rgba(0,0,0,.35)' });\n    const contentBox = page.parentNode;\n    contentBox.insertBefore(auditBanner, contentBox.firstChild);\n    const checkAudit = () => api('getAuditStatus').then((r) => {\n      if (!r || !r.success || r.level === 'ok') { auditBanner.hidden = true; return; }\n      const why = Array.isArray(r.reasons) && r.reasons.length ? ' (' + r.reasons.join('; ') + ')' : '';\n      if (r.level === 'full' && r.blocked) {\n        auditBanner.style.background = '#b91c1c';\n        auditBanner.textContent = 'AUDIT LOG FULL: remote sessions, terminals, commands, password changes and other changes are blocked until space is freed' + why + '. Ask a global admin to free space or review the audit settings.';\n      } else if (r.level === 'full') {\n        auditBanner.style.background = '#c2410c';\n        auditBanner.textContent = 'AUDIT LOG FULL: actions are still allowed because the server is set to continue, but they may not be recorded' + why + '. Free space now.';\n      } else {\n        auditBanner.style.background = '#b45309';\n        auditBanner.textContent = 'Audit storage is nearly full' + why + '. Actions will be blocked if it fills up.';\n      }\n      auditBanner.hidden = false;\n    }).catch(() => { /* the banner is optional */ });\n    checkAudit();\n    setInterval(checkAudit, 60000);"}, {"file": "public/index.html", "op": "replace", "find": "    onclick: () => {\n      if (!SAFE_ID.test(id)) return msg('That device ID cannot go in a link.', true);\n      msg('Opening a terminal (the client will ask for the password)');\n      location.href = 'htdterm://' + encodeURIComponent(id);\n    }", "replace": "    onclick: async () => {\n      if (!SAFE_ID.test(id)) return msg('That device ID cannot go in a link.', true);\n      let r = null;\n      try { r = await api('recordTerminal', { device_id: id }); } catch (err) { r = null; }\n      if (!r || !r.success) return msg('Terminal not opened: ' + ((r && (r.error || r.code)) || 'the audit entry could not be saved'), true);\n      msg('Opening a terminal (the client will ask for the password)');\n      location.href = 'htdterm://' + encodeURIComponent(id);\n    }"}, {"file": "security.example.json", "op": "replace", "find": "  \"trusted_ips\": []", "replace": "  \"audit\": { \"retention_days\": 365, \"archive_dir\": \"audit-archive\", \"max_db_mb\": 2048, \"reserve_percent\": 10, \"min_free_mb\": 500, \"when_full\": \"block\" },\n  \"logging\": { \"file\": true, \"dir\": \"logs\", \"max_mb\": 10, \"keep\": 10 },\n  \"trusted_ips\": []"}, {"file": ".gitignore", "op": "append", "text": "logs/\naudit-archive/\n"}], "markers": {"server.js": "require('./auditkeeper')", "admins.js": "getAuditStatus", "public/common.js": "auditbanner", "public/index.html": "api('recordTerminal'", "security.example.json": "\"retention_days\"", ".gitignore": "audit-archive"}};

function syntaxOk(file, text) {
  let code = text;
  if (file.endsWith('.json')) { try { JSON.parse(text); return null; } catch (e) { return file + ': ' + e.message; } }
  if (!file.endsWith('.js') && !file.endsWith('.html')) return null;
  if (file.endsWith('.html')) {
    const scripts = [...text.matchAll(/<script>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
    code = scripts[scripts.length - 1] || '';
  }
  const tmp = path.join(os.tmpdir(), 'patch-audit-' + process.pid + '.js');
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
