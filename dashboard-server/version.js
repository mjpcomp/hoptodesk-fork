'use strict';
// Dashboard version: a date serial like a DNS SOA serial, YYYYMMDDNN (for example 2026122201 = 22 Dec 2026, revision 01).
// version.json holds it; run "node bump-version.js" before you publish a change. The server also looks at the
// copy on GitHub every few hours so global admins can see when they are behind. Set UPDATE_CHECK=off to stop that.
const fs = require('fs');
const path = require('path');
const { execFileSync } = require('child_process');

const SERIAL = /^\d{10}$/;
const readSerial = (file) => {
  try {
    const v = String(JSON.parse(fs.readFileSync(file, 'utf8')).version || '');
    return SERIAL.test(v) ? v : '';
  } catch (e) { return ''; }
};

module.exports = function install({ adminActions }) {
  const version = readSerial(path.join(__dirname, 'version.json')) || '0000000000';
  let commit = '';
  try {
    commit = execFileSync('git', ['rev-parse', '--short', 'HEAD'], { cwd: __dirname, timeout: 2000, stdio: ['ignore', 'pipe', 'ignore'] }).toString().trim();
  } catch (e) { /* not a git checkout, or git is not installed */ }
  console.log('dashboard version ' + version + (commit ? ' (commit ' + commit + ')' : ''));

  const enabled = String(process.env.UPDATE_CHECK || '').toLowerCase() !== 'off';
  const url = process.env.UPDATE_CHECK_URL || 'https://raw.githubusercontent.com/mjpcomp/hoptodesk-fork/main-custom/dashboard-server/version.json';
  const state = { latest: '', checked_at: 0, error: '' };

  async function check() {
    try {
      const r = await fetch(url, { signal: AbortSignal.timeout(8000), headers: { 'User-Agent': 'dashboard-server-update-check' } });
      if (!r.ok) throw new Error('HTTP ' + r.status);
      const v = String((await r.json()).version || '');
      if (!SERIAL.test(v)) throw new Error('unexpected version format');
      state.latest = v;
      state.error = '';
      if (v > version) console.log('[update] a newer dashboard version is available: ' + v + ' (this one is ' + version + ')');
    } catch (e) {
      state.error = String(e.message || e).slice(0, 120);
    }
    state.checked_at = Date.now();
  }
  if (enabled) {
    setTimeout(check, 5000).unref();
    setInterval(check, 6 * 3600 * 1000).unref();
  }

  const base = adminActions.getServerInfo;
  adminActions.getServerInfo = async (i) => {
    const r = base ? await base(i) : { success: true };
    r.version = version;
    if (commit) r.commit = commit;
    const a = i && i._admin;
    if (a && a.perms && a.perms.has('*') && a.scope && a.scope.all) {
      r.update = { enabled, latest: state.latest, available: !!(state.latest && state.latest > version), checked_at: state.checked_at, error: state.error };
    }
    return r;
  };
  return { version, check };
};
