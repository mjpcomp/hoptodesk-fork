(async function () {
  let b = {};
  try {
    const r = await fetch('/admin/auth/branding', { method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json' }, body: '{}' });
    const j = await r.json();
    if (j && j.branding) b = j.branding;
  } catch (e) { /* placeholders stay */ }
  const missing = new Set();
  for (const s of document.querySelectorAll('[data-b]')) {
    const k = s.dataset.b;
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
