'use strict';
// Run from dashboard-server:  node patch-install-docs.js
// New-device quarantine, reviewers, invite codes with limits and revoke, and an optional webhook.
// Every edit is checked first; if any anchor is missing or a result has a syntax error, nothing is written.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const DATA = {"edits": [{"file": "INSTALL.md", "op": "replace", "find": "## The Terminal button\n", "replace": "## New devices, invite codes and reviewers\n\nEvery device enrolls with an invite code. What happens next depends on the code.\n\n**Quarantine.** A new device, or an existing device that registers again with a code and without its saved key, is placed in the \"New devices\" group. Only global admins and the reviewers named on the New devices page (Settings tab) can see that group and its devices. Everyone else gets no sign of them in the device list, group list, audit log, tickets or sessions. A device that registers again also loses its stored password, and its earlier groups are offered when it is approved.\n\n**What a reviewer can do.** The Waiting tab lists the devices with how they enrolled and whether they are online. A reviewer can connect, browse files and open a terminal to find out whose machine it is, as far as their role allows. Sending passwords, network settings, client settings or a per-device policy, running commands, and Backstage changes are blocked until the device is approved. Approving moves the device into a group and applies that group's policy. Approving needs the `policy.assign` permission, and a reviewer can only approve into groups in their scope.\n\n**Invite codes.** Create and revoke codes on the Invite codes tab. Each code can have a label, an expiry time and a limit on how many devices may use it. Revoking a code stops new enrollments with it. \"Revoke and quarantine\" also sends every device that enrolled with that code back to quarantine. Devices that are already enrolled keep working after a plain revoke.\n\n**Codes for a planned rollout.** A code can skip quarantine and put devices straight into a chosen group. It needs a label and an expiry time, a device limit, or both, so that an unused code cannot stay valid. The longest expiry allowed is 90 days. To allow a code with no limit, for a closed network where nobody can take over a device, set `ALLOW_PERMANENT_SKIP_CODES=true` in the server's environment. It is deliberately not a web setting.\n\n**Settings.** The Settings tab turns quarantine on or off, names the reviewers, and sets an optional webhook for new devices, devices that registered again, devices enrolled without quarantine, and revoked codes. Turning quarantine off does not release devices that are already waiting. The quarantine group cannot be deleted while quarantine is on or while devices are waiting in it.\n\n**Same machine, same key.** A device that still holds its saved key and registers again is treated as the same device and is not quarantined. A device is quarantined when it enrolls as a new ID, or when it registers with a code but without a key the server accepts, as after a reinstall that wiped its settings.\n\nEverything here is recorded in the audit log: `device_quarantined`, `device_approved`, `device_enrolled`, `enroll_refused`, `create_invite`, `revoke_invite` and `save_enrollment_settings`.\n\n## The Terminal button\n"}], "markers": {"INSTALL.md": "## New devices, invite codes and reviewers"}};

function syntaxOk(file, text) {
  let code = text;
  if (file.endsWith('.json')) { try { JSON.parse(text); return null; } catch (e) { return file + ': ' + e.message; } }
  if (!file.endsWith('.js') && !file.endsWith('.html')) return null;
  if (file.endsWith('.html')) {
    const scripts = [...text.matchAll(/<script>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
    code = scripts[scripts.length - 1] || '';
  }
  const tmp = path.join(os.tmpdir(), 'patch-install-docs-' + process.pid + '.js');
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
