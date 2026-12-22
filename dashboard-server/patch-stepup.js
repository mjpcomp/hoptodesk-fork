'use strict';
// Run from dashboard-server: node patch-stepup.js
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
  ['api signature', '  async function api(action, params) {',
`  let stepupPromise = null;
  function askStepup() {
    if (stepupPromise) return stepupPromise;
    const p = new Promise((resolve) => {
      const code = el('input', { type: 'text', autocomplete: 'one-time-code', inputMode: 'numeric', size: 14 });
      const close = (ok) => { const m = $('#stepup'); if (m) m.remove(); resolve(ok); };
      const go = async () => {
        let j = {};
        try {
          const r = await fetch('/admin/auth/stepup', { method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': csrf }, body: JSON.stringify({ code: code.value }) });
          j = await r.json();
        } catch (e) { j = { error: e.message }; }
        if (j.success) return close(true);
        msg(j.error || 'That code is not valid.', true);
      };
      code.onkeydown = (e) => { if (e.key === 'Enter') go(); };
      const box = el('div', { className: 'modal' },
        el('h2', { textContent: 'Confirm it is you' }),
        el('div', { className: 'note', textContent: 'This action needs a fresh code from your authenticator app, or a backup code. If you just signed in, wait for the next code to appear. After you confirm, you will not be asked again for a few minutes.' }),
        el('div', { className: 'field' }, code),
        el('div', { className: 'tools' }, el('button', { textContent: 'Confirm', onclick: go }), el('button', { className: 'alt', textContent: 'Cancel', onclick: () => close(false) })));
      document.body.append(el('div', { className: 'modal-bg', id: 'stepup' }, box));
      code.focus();
    });
    stepupPromise = p;
    p.then(() => { stepupPromise = null; });
    return p;
  }

  async function api(action, params, retried) {`],
  ['api result', "      throw new Error('unauthorized');\n    }\n    return r.json();\n  }",
`      throw new Error('unauthorized');
    }
    const out = await r.json();
    if (out && out.code === 'stepup_required' && !retried && csrf && (await askStepup())) return api(action, params, true);
    return out;
  }`]
], 'askStepup');

const server = patch('server.js', [
  ['pass the session', '{ _user: a.user }', '{ _user: a.user, _session: a.session }']
], '_session: a.session');

for (const x of [common, server]) if (x) { fs.writeFileSync(x.p, x.text); console.log('patched ' + path.basename(x.p)); }
