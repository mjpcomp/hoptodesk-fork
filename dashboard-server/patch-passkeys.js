'use strict';
// Run from dashboard-server: node patch-passkeys.js
const fs = require('fs');
const path = require('path');

function patch(file, edits, marker) {
  const p = path.join(__dirname, file);
  let s = fs.readFileSync(p, 'utf8');
  if (s.includes(marker)) { console.log(file + ': already patched'); return null; }
  const crlf = s.includes('\r\n');
  if (crlf) s = s.replace(/\r\n/g, '\n');
  for (const [name, find, rep] of edits) {
    const n = s.split(find).length - 1;
    if (n !== 1) throw new Error(file + ': cannot find the place for "' + name + '" (' + n + ' matches). Nothing was changed.');
    s = s.replace(find, () => rep);
  }
  return { p, text: crlf ? s.replace(/\n/g, '\r\n') : s };
}

const common = patch('public/common.js', [
  ['modal append', "      document.body.append(el('div', { className: 'modal-bg', id: 'stepup' }, box));",
`      (async () => {
        try {
          const post = (path, body) => fetch('/admin/auth/' + path, { method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': csrf }, body: JSON.stringify(body || {}) }).then((r) => r.json());
          const st = await post('passkey/status');
          if (!st.success || !st.count) return;
          if (!window.HTDWebAuthn) {
            await new Promise((ok, no) => { const sc = document.createElement('script'); sc.src = 'webauthn.js'; sc.onload = ok; sc.onerror = no; document.head.append(sc); });
          }
          if (!window.HTDWebAuthn.supported()) return;
          const btn = el('button', { className: 'alt', textContent: 'Use passkey or security key', onclick: async () => {
            try {
              const o = await post('passkey/stepup/options');
              if (!o.success) return msg(o.error || 'Passkey is not available.', true);
              const resp = await window.HTDWebAuthn.get(o.options);
              const j = await post('passkey/stepup/verify', { response: resp });
              if (j.success) close(true); else msg(j.error || 'The passkey check failed.', true);
            } catch (e) { msg('The passkey request was cancelled or failed.', true); }
          } });
          const tools = box.querySelector('.tools');
          if (tools) tools.prepend(btn);
        } catch (e) { /* the code box still works */ }
      })();
      document.body.append(el('div', { className: 'modal-bg', id: 'stepup' }, box));`],
  ['export', "window.UI = { $, el, api, msg, field, when, ago, boot, allowed, pref: (k) => loadPrefs()[k] };",
   "window.UI = { $, el, api, msg, field, when, ago, boot, allowed, stepup: askStepup, pref: (k) => loadPrefs()[k] };"]
], 'passkey/stepup/options');

if (common) { fs.writeFileSync(common.p, common.text); console.log('patched common.js'); }
