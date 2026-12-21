(function () {
  const $ = (s, r) => (r || document).querySelector(s);
  function el(tag, props, ...kids) {
    const e = document.createElement(tag);
    Object.assign(e, props || {});
    for (const k of kids) if (k != null) e.append(k);
    return e;
  }
  let token = sessionStorage.getItem('admin_token') || '';

  async function api(action, params) {
    const headers = { 'Content-Type': 'application/json' };
    if (token) headers.Authorization = 'Bearer ' + token;
    const r = await fetch('/admin/api?action=' + encodeURIComponent(action), { method: 'POST', headers, body: JSON.stringify(params || {}) });
    if (r.status === 401) {
      token = '';
      sessionStorage.removeItem('admin_token');
      const t = prompt('Admin token');
      if (!t) throw new Error('unauthorized');
      token = t;
      sessionStorage.setItem('admin_token', t);
      return api(action, params);
    }
    return r.json();
  }

  function msg(text, bad) {
    let box = $('#toast');
    if (!box) {
      box = el('div', { id: 'toast' });
      document.body.append(box);
    }
    const t = el('div', { className: 'toast' + (bad ? ' bad' : ''), textContent: text });
    box.append(t);
    setTimeout(() => t.remove(), bad ? 9000 : 4500);
  }

  const field = (label, node) => el('div', { className: 'field' }, el('label', { textContent: label }), node);
  const when = (v) => (v ? new Date(v).toLocaleString() : '');

  const NAV = [
    { id: 'devices', label: 'Devices', href: './', perm: 'devices.view' },
    { id: 'policy', label: 'Policy', href: 'policy.html', perm: 'policy.view' },
    { id: 'tickets', label: 'Tickets', href: 'tickets.html', perm: 'tickets.view' },
    { id: 'admins', label: 'Admins', href: 'admins.html', perm: 'admins.manage' }
  ];
  let ME = null;
  const allowed = (perm) => !ME || !ME.success || ME.permissions.includes('*') || ME.permissions.includes(perm);

  async function boot(active, title) {
    const page = $('#page');
    const nav = el('nav');
    const me = el('div', { className: 'me' });
    const side = el('aside', { className: 'side' }, el('div', { className: 'brand', textContent: 'Device Dashboard' }), nav, me);
    const top = el('header', { className: 'top' }, el('h1', { textContent: title }), el('div', { className: 'grow' }), el('div', { id: 'top-actions' }));
    document.body.prepend(el('div', { className: 'shell' }, side, el('div', { className: 'content' }, top, page)));
    try { ME = await api('whoami'); } catch (e) { ME = null; }
    for (const n of NAV) {
      if (n.id === active || allowed(n.perm)) nav.append(el('a', { href: n.href, textContent: n.label, className: n.id === active ? 'on' : '' }));
    }
    if (ME && ME.success) {
      me.append(el('b', { textContent: ME.name }), ME.role + (ME.scope.all ? '' : ' (limited scope)'));
      if (sessionStorage.getItem('admin_token')) {
        me.append(el('br'), el('button', { className: 'ghost small', textContent: 'Sign out', onclick: () => { sessionStorage.removeItem('admin_token'); location.reload(); } }));
      }
    }
    return ME;
  }

  window.UI = { $, el, api, msg, field, when, boot, allowed };
})();
