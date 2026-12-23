'use strict';
// Run from dashboard-server:  node patch-docs2.js
// Backstage event logs: level choices named for what the device really returns, plus a filter on the loaded entries.
// Every edit is checked first; if any anchor is missing or a result has a syntax error, nothing is written.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const DATA = {"edits": [{"file": "INSTALL.md", "op": "slice", "from": "## First sign-in\n", "to": "## The Terminal button\n", "replace": "## First sign-in\n\n1. Start the server. The startup lines list the settings in force.\n2. Open `/admin/` through the proxy and sign in. While no global admin has finished setup, the `ADMIN_TOKEN` works. Accounts listed in `BOOTSTRAP_ADMINS` start as global admins.\n3. A global admin creates each admin from the Admins page, which gives a one-time setup link. The person opens it, chooses a password and enrolls an authenticator app or a passkey. Links last `SETUP_LINK_HOURS` (24 by default). After a global admin finishes setup, token sign-in is turned off unless `ALLOW_API_TOKENS=true`.\n4. Add a passkey or security key as soon as you can, and keep backup codes somewhere safe.\n\n## Recovery and checks\n\n`localauth.js` has a command line for lockouts and lost devices. Run it from the `dashboard-server` folder, with the same environment as the server (`DB_PATH` and `SECRET_KEY`). In Docker, run it inside the container, for example `docker compose exec dashboard node localauth.js list`.\n\n| Command | What it does |\n| --- | --- |\n| `node localauth.js list` | Lists the local sign-in accounts. |\n| `node localauth.js unlock <username>` | Clears a lockout for one account. `--all` clears every account. |\n| `node localauth.js reset <username>` | Starts the account over. It removes the password, authenticator, backup codes and passkeys, ends the account's sessions, and prints a new setup link. |\n| `node localauth.js passkeys-clear <username> [host]` | Removes the account's passkeys, optionally only those for one hostname. Use it after the dashboard moves to a new hostname. |\n| `node localauth.js check-config` | Checks `security.json`. |\n\nKeep at least one global admin whose sign-in works. If every global admin is locked out, `unlock` or `reset` from the server console is the way back in.\n\n"}], "markers": {"INSTALL.md": "## Recovery and checks"}};

function syntaxOk(file, text) {
  let code = text;
  if (file.endsWith('.json')) { try { JSON.parse(text); return null; } catch (e) { return file + ': ' + e.message; } }
  if (!file.endsWith('.js') && !file.endsWith('.html')) return null;
  if (file.endsWith('.html')) {
    const scripts = [...text.matchAll(/<script>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
    code = scripts[scripts.length - 1] || '';
  }
  const tmp = path.join(os.tmpdir(), 'patch-docs2-' + process.pid + '.js');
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
