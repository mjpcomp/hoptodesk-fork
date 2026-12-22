(async function () {
  const call = async (path) => {
    const r = await fetch('/admin/auth/' + path, { method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json' }, body: '{}' });
    return r.json();
  };
  let b = {};
  try {
    const j = await call('branding');
    if (j && j.branding) b = j.branding;
  } catch (e) { /* placeholders stay */ }
  const emailsSet = b.emails_set || [];
  let contact = null;
  const missing = new Set();
  for (const s of document.querySelectorAll('[data-b]')) {
    const k = s.dataset.b;
    if (/_email$/.test(k)) {
      if (!emailsSet.includes(k)) { missing.add(k); continue; }
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'reveal';
      btn.textContent = 'Show email address';
      btn.onclick = async () => {
        btn.disabled = true;
        try {
          if (!contact) { const j = await call('branding/contact'); contact = j && j.contact; }
          const v = contact && contact[k];
          if (!v) { btn.textContent = 'Unavailable, try again later'; btn.disabled = false; return; }
          const a = document.createElement('a');
          a.href = 'mailto:' + v;
          a.textContent = v;
          btn.replaceWith(a);
        } catch (e) { btn.textContent = 'Unavailable, try again later'; btn.disabled = false; }
      };
      s.replaceChildren(btn);
      continue;
    }
    const v = b[k];
    if (v !== undefined && v !== null && String(v) !== '') s.textContent = String(v);
    else if (!s.hasAttribute('data-optional')) missing.add(k);
  }
  for (const s of document.querySelectorAll('[data-b-if]')) s.hidden = !b[s.dataset.bIf];
  const box = document.querySelector('.draft');
  if (box) {
    if (missing.size) box.textContent = 'Template. Add these under "branding" in security.json, then reload this page: ' + Array.from(missing).join(', ') + '. Check every statement matches how you run the dashboard and have the page reviewed before you publish it.';
    else box.remove();
  }
})();
