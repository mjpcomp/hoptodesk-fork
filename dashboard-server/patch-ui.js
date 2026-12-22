'use strict';
// Run from dashboard-server: node patch-ui.js
const fs = require('fs');
const path = require('path');

function patch(file, edits, marker) {
  const p = path.join(__dirname, 'public', file);
  let s = fs.readFileSync(p, 'utf8');
  if (s.includes(marker)) { console.log(file + ': already patched'); return null; }
  const crlf = s.includes('\r\n');
  if (crlf) s = s.replace(/\r\n/g, '\n');
  for (const [name, find, rep] of edits) {
    const n = typeof find === 'string' ? s.split(find).length - 1 : (s.match(find) ? 1 : 0);
    if (n !== 1) throw new Error(file + ': cannot find the place for "' + name + '" (' + n + ' matches). Nothing was changed.');
    s = s.replace(find, () => rep);
  }
  return { p, text: crlf ? s.replace(/\n/g, '\r\n') : s };
}

const common = patch('common.js', [
  ['api function', /  let token = sessionStorage\.getItem\('admin_token'\) \|\| '';\n\n  async function api\(action, params\) \{[\s\S]*?\n  \}\n/,
`  let token = sessionStorage.getItem('admin_token') || '';
  let csrf = sessionStorage.getItem('csrf') || '';
  const toLogin = () => {
    sessionStorage.removeItem('admin_token');
    sessionStorage.removeItem('csrf');
    location.href = 'login.html?next=' + encodeURIComponent(location.pathname.split('/').pop() || './');
  };

  async function api(action, params) {
    if (!csrf && !token) {
      try {
        const m = await fetch('/admin/auth/me', { method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json' }, body: '{}' });
        if (m.ok) {
          csrf = (await m.json()).csrf || '';
          if (csrf) sessionStorage.setItem('csrf', csrf);
        }
      } catch (e) { /* the request below decides */ }
    }
    const headers = { 'Content-Type': 'application/json' };
    if (token) headers.Authorization = 'Bearer ' + token;
    if (csrf) headers['X-CSRF-Token'] = csrf;
    const r = await fetch('/admin/api?action=' + encodeURIComponent(action), { method: 'POST', headers, credentials: 'same-origin', body: JSON.stringify(params || {}) });
    if (r.status === 401) {
      toLogin();
      throw new Error('unauthorized');
    }
    return r.json();
  }
`],
  ['sign out button', /    if \(sessionStorage\.getItem\('admin_token'\)\) \{[\s\S]*?\n    \}\n/,
`    me.append(el('button', { className: 'ghost small', textContent: 'Account', onclick: () => { location.href = 'account.html'; } }));
    if (csrf || sessionStorage.getItem('admin_token')) {
      me.append(el('button', { className: 'ghost small', textContent: 'Sign out', onclick: async () => {
        try {
          await fetch('/admin/auth/logout', { method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': csrf }, body: '{}' });
        } catch (e) { /* leaving anyway */ }
        toLogin();
      } }));
    }
`]
], "/admin/auth/logout");

const admins = patch('admins.html', [
  ['table header', "'Token', 'Status'", "'Token', 'Sign-in', 'Status'"],
  ['load data', "const [r, a, g] = await Promise.all([api('listRoles'), api('listAdmins'), api('listGroups')]);",
    "const [r, a, g, la] = await Promise.all([api('listRoles'), api('listAdmins'), api('listGroups'), api('listLocalAuth')]);"],
  ['store data', "GROUPS = g.groups || [];",
    "GROUPS = g.groups || [];\n  LOCAL = {};\n  for (const x of (la.accounts || [])) LOCAL[x.admin_id] = x;"],
  ['helpers', "function renderAdmins() {",
`let LOCAL = {};

function signinPill(a) {
  const l = LOCAL[a.id];
  let text = 'None';
  if (l) text = l.has_password ? (l.mfa ? 'Password + 2-step' : 'Enrolling') : (l.setup_pending ? 'Link sent' : 'Link expired');
  return el('span', { className: 'pill ' + (l && l.mfa ? 'ok' : ''), textContent: text });
}

function signinButton(a) {
  const l = LOCAL[a.id];
  const label = !l ? 'Set up sign-in' : (l.has_password ? 'Reset sign-in' : 'New setup link');
  return el('button', { textContent: label, className: 'small alt', onclick: async () => {
    let r;
    if (!l) {
      const u = prompt('Username for ' + a.display_name + ' (3 to 32 characters: letters, digits, dot, dash, underscore)', a.display_name.toLowerCase().replace(/[^a-z0-9._-]/g, ''));
      if (!u) return;
      r = await api('createSetupLink', { id: a.id, username: u });
    } else if (l.has_password) {
      if (!confirm('This removes the password and authenticator for ' + a.display_name + ', signs them out, and makes a new setup link. Continue?')) return;
      r = await api('resetLocalAuth', { id: a.id });
    } else {
      r = await api('createSetupLink', { id: a.id });
    }
    if (!r.success) { msg('Failed: ' + (r.error || r.code), true); return; }
    prompt('Send this one-time link to ' + a.display_name + '. It works once and expires:', new URL(r.path, location.href).href);
    refreshAll();
  } });
}

function renderAdmins() {`],
  ['table cell', "el('td', {}, el('span', { className: 'pill ' + (a.has_token ? 'ok' : ''), textContent: a.has_token ? 'Yes' : 'No' })),",
    "el('td', {}, el('span', { className: 'pill ' + (a.has_token ? 'ok' : ''), textContent: a.has_token ? 'Yes' : 'No' })),\n      el('td', {}, signinPill(a)),"],
  ['row button', "\n    act.append(el('button', { textContent: 'Delete', className: 'small danger'",
    "\n    act.append(signinButton(a));\n    act.append(el('button', { textContent: 'Delete', className: 'small danger'"]
], 'signinButton');

for (const x of [common, admins]) if (x) { fs.writeFileSync(x.p, x.text); console.log('patched ' + path.basename(x.p)); }
