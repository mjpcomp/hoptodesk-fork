'use strict';
// Run from dashboard-server:  node patch-hardening.js
// Security hardening: response headers, log masking, network settings need a valid invite or device key, MCP payload check.
// Every edit is checked first; if any anchor is missing or a result has a syntax error, nothing is written.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const DATA = {"edits": [{"file": "server.js", "op": "replace", "find": "app.use(express.urlencoded({ extended: false }));\n", "replace": "app.use((req, res, next) => {\n  res.set('X-Content-Type-Options', 'nosniff');\n  res.set('X-Frame-Options', 'DENY');\n  res.set('Referrer-Policy', 'no-referrer');\n  res.set('Permissions-Policy', 'camera=(), microphone=(), geolocation=()');\n  res.set('Content-Security-Policy', \"frame-ancestors 'none'; base-uri 'self'; object-src 'none'; form-action 'self'\");\n  if (req.secure) res.set('Strict-Transport-Security', 'max-age=15552000');\n  next();\n});\napp.use(express.urlencoded({ extended: false }));\n"}, {"file": "server.js", "op": "replace", "find": ".replace(/device_key=[^&]*/, 'device_key=***')", "replace": ".replace(/(device_key|invite_code|enrollment_token|password)=[^&]*/g, '$1=***')"}, {"file": "server.js", "op": "replace", "find": "  getNetworkSettingsByInvite() {\n    const e = process.env;\n", "replace": "  getNetworkSettingsByInvite(i) {\n    // The network settings can include TURN credentials, so only a valid invite or a registered device gets them.\n    const dev = i.device_id && i.device_key ? db.prepare('SELECT device_key FROM devices WHERE device_id = ?').get(String(i.device_id)) : null;\n    if (!getInvite(i.invite_code) && !(dev && safeEq(i.device_key, dev.device_key))) return { success: false };\n    const e = process.env;\n"}, {"file": "backstage.js", "op": "replace", "find": "    const p = i.payload || {};\n    if (p.method === 'tools/call' && process.env.ENABLE_RAW_MCP !== 'true') {", "replace": "    const p = i.payload || {};\n    if (typeof p !== 'object' || Array.isArray(p)) return { success: false, error: 'payload must be a single JSON-RPC object' };\n    if (/tools\\/call/i.test(String(p.method || '')) && process.env.ENABLE_RAW_MCP !== 'true') {"}], "markers": {"server.js": "frame-ancestors 'none'", "backstage.js": "payload must be a single JSON-RPC object"}};

function syntaxOk(file, text) {
  let code = text;
  if (file.endsWith('.json')) { try { JSON.parse(text); return null; } catch (e) { return file + ': ' + e.message; } }
  if (!file.endsWith('.js') && !file.endsWith('.html')) return null;
  if (file.endsWith('.html')) {
    const scripts = [...text.matchAll(/<script>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
    code = scripts[scripts.length - 1] || '';
  }
  const tmp = path.join(os.tmpdir(), 'patch-hardening-' + process.pid + '.js');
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
