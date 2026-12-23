(function () {
  const $ = (s, r) => (r || document).querySelector(s);
  function el(tag, props, ...kids) {
    const e = document.createElement(tag);
    Object.assign(e, props || {});
    for (const k of kids) if (k != null) e.append(k);
    return e;
  }

  // Appearance: saved per browser.
  const PREF_KEY = 'ui_theme_v1';
  const DEFAULTS = { theme: 'light', accent: '#2563eb', density: 'comfortable', size: '14', brand: 'Device Dashboard', side: '', logoBg: 'none', showNull: false };
  const THEMES = {
    light: { '--bg': '#f4f6fa', '--card': '#ffffff', '--ink': '#1b2437', '--muted': '#667085', '--line': '#e4e7ee', '--input': '#ffffff', '--alt': '#ffffff', '--hover': '#f8faff', '--soft': '#eef1f6', '--tab': '#e4e9f2', '--side': '#0f172a', '--side-ink': '#cbd5e1', '--side-hover': '#1e293b', '--side-line': '#1e293b', '--bubble': '#ffffff', '--bubble-support': '#eef4ff', '--ok': '#16a34a', '--warn': '#d97706', '--bad': '#dc2626', '--info': '#2563eb' },
    dark: { '--bg': '#0b1220', '--card': '#131c2e', '--ink': '#e5e9f2', '--muted': '#93a0b8', '--line': '#243049', '--input': '#0f1829', '--alt': '#17223a', '--hover': '#182440', '--soft': '#1c2942', '--tab': '#1c2942', '--side': '#070d19', '--side-ink': '#b6c2d6', '--side-hover': '#14203a', '--side-line': '#14203a', '--bubble': '#17223a', '--bubble-support': '#172a4d', '--ok': '#22c55e', '--warn': '#f59e0b', '--bad': '#f87171', '--info': '#60a5fa' },
    graphite: { '--bg': '#17181b', '--card': '#212226', '--ink': '#ececf0', '--muted': '#9a9ca6', '--line': '#34363c', '--input': '#1b1c20', '--alt': '#2a2b30', '--hover': '#2a2c31', '--soft': '#2e3036', '--tab': '#2e3036', '--side': '#101113', '--side-ink': '#b4b6be', '--side-hover': '#232428', '--side-line': '#232428', '--bubble': '#2a2b30', '--bubble-support': '#25304a', '--ok': '#4ade80', '--warn': '#fbbf24', '--bad': '#f87171', '--info': '#60a5fa' }
  };
  function loadPrefs() {
    try { return Object.assign({}, DEFAULTS, JSON.parse(localStorage.getItem(PREF_KEY) || '{}')); } catch (e) { return Object.assign({}, DEFAULTS); }
  }
  function readable(hex) {
    const m = /^#?([0-9a-f]{6})$/i.exec(String(hex || ''));
    if (!m) return '#ffffff';
    const n = parseInt(m[1], 16);
    const lum = (0.299 * ((n >> 16) & 255) + 0.587 * ((n >> 8) & 255) + 0.114 * (n & 255)) / 255;
    return lum > 0.62 ? '#111827' : '#ffffff';
  }
  function applyPrefs(p) {
    const root = document.documentElement;
    const t = THEMES[p.theme] || THEMES.light;
    for (const [k, v] of Object.entries(t)) root.style.setProperty(k, v);
    root.style.setProperty('--brand', p.accent);
    root.style.setProperty('--brand-ink', readable(p.accent));
    root.style.setProperty('--info', p.accent);
    root.style.setProperty('--pad', p.density === 'compact' ? '4px' : '10px');
    root.style.setProperty('--fs', (Number(p.size) || 14) + 'px');
    root.style.colorScheme = p.theme === 'light' ? 'light' : 'dark';
    const side = /^#[0-9a-f]{6}$/i.test(p.side || '') ? p.side : '';
    if (side) {
      const ink = readable(side) === '#ffffff' ? '#e2e8f0' : '#334155';
      root.style.setProperty('--side', side);
      root.style.setProperty('--side-ink', ink);
      root.style.setProperty('--side-hover', 'color-mix(in srgb, ' + ink + ' 14%, ' + side + ')');
      root.style.setProperty('--side-line', 'color-mix(in srgb, ' + ink + ' 22%, ' + side + ')');
    }
    root.style.setProperty('--side-title', side ? readable(side) : '#ffffff');
  }
  applyPrefs(loadPrefs());

  let ME = null;
  let logoBox = null;

  function applyLogo() {
    const box = $('.logo');
    if (!box) return;
    const bg = loadPrefs().logoBg;
    box.className = 'logo' + (bg === 'light' ? ' plate-light' : (bg === 'dark' ? ' plate-dark' : ''));
  }

  function openAppearance() {
    if ($('#appearance')) return;
    const p = loadPrefs();
    const save = (patch) => {
      Object.assign(p, patch);
      localStorage.setItem(PREF_KEY, JSON.stringify(p));
      applyPrefs(p);
      applyLogo();
      window.dispatchEvent(new Event('uiprefs'));
    };
    const close = () => { const m = $('#appearance'); if (m) m.remove(); };
    const theme = el('select');
    for (const [id, label] of [['light', 'Light'], ['dark', 'Dark'], ['graphite', 'Graphite']]) theme.append(el('option', { value: id, textContent: label }));
    theme.value = p.theme;
    theme.onchange = () => {
      save({ theme: theme.value });
      if (!p.side) sideIn.value = THEMES[p.theme]['--side'];
    };
    const custom = el('input', { type: 'color', value: p.accent });
    const sw = el('div');
    const mark = () => { for (const b of sw.querySelectorAll('.swatch')) b.classList.toggle('on', b.dataset.c === p.accent.toLowerCase()); };
    for (const c of ['#2563eb', '#7c3aed', '#db2777', '#dc2626', '#ea580c', '#16a34a', '#0891b2']) {
      const b = el('button', { className: 'swatch', title: c });
      b.style.background = c;
      b.dataset.c = c;
      b.onclick = () => { save({ accent: c }); custom.value = c; mark(); };
      sw.append(b);
    }
    sw.append(custom);
    custom.oninput = () => { save({ accent: custom.value }); mark(); };
    const sideIn = el('input', { type: 'color', value: p.side || (THEMES[p.theme] || THEMES.light)['--side'] });
    sideIn.oninput = () => save({ side: sideIn.value });
    const sideReset = el('button', { className: 'alt small', textContent: 'Theme default', onclick: () => {
      save({ side: '' });
      sideIn.value = (THEMES[p.theme] || THEMES.light)['--side'];
    } });
    const sideRow = el('div', { className: 'row2' }, sideIn, sideReset);
    const logoBg = el('select');
    for (const [id, label] of [['none', 'Transparent (no background)'], ['light', 'Light plate'], ['dark', 'Dark plate']]) logoBg.append(el('option', { value: id, textContent: label }));
    logoBg.value = p.logoBg;
    logoBg.onchange = () => save({ logoBg: logoBg.value });
    const density = el('select');
    for (const [id, label] of [['comfortable', 'Comfortable'], ['compact', 'Compact']]) density.append(el('option', { value: id, textContent: label }));
    density.value = p.density;
    density.onchange = () => save({ density: density.value });
    const size = el('select');
    for (const [id, label] of [['13', 'Small'], ['14', 'Medium'], ['16', 'Large']]) size.append(el('option', { value: id, textContent: label }));
    size.value = String(p.size);
    size.onchange = () => save({ size: size.value });
    const nulls = el('select');
    for (const [id, label] of [['hide', 'Hide readings with no value'], ['show', 'Show them as null (for troubleshooting)']]) nulls.append(el('option', { value: id, textContent: label }));
    nulls.value = p.showNull ? 'show' : 'hide';
    nulls.onchange = () => save({ showNull: nulls.value === 'show' });
    const brand = el('input', { value: p.brand, maxLength: 40 });
    brand.oninput = () => {
      save({ brand: brand.value || DEFAULTS.brand });
      const b = $('.brand');
      if (b) b.textContent = p.brand;
    };
    const row = (label, node) => el('div', { className: 'field' }, el('label', { textContent: label }), node);

    const isGlobal = ME && ME.success ? (ME.permissions.includes('*') && ME.scope.all) : true;
    let logoRow = null;
    if (isGlobal) {
      const file = el('input', { type: 'file', accept: 'image/png,image/svg+xml,image/jpeg,image/webp,image/gif' });
      const upload = el('button', { className: 'small', textContent: 'Upload', onclick: () => {
        const f = file.files && file.files[0];
        if (!f) return msg('Choose an image file first.', true);
        if (f.size > 512 * 1024) return msg('That file is over 512 KB. Use a smaller image.', true);
        const rd = new FileReader();
        rd.onload = async () => {
          const url = String(rd.result);
          try {
            const r = await api('saveLogo', { data_url: url });
            if (!r.success) return msg('Could not save the logo: ' + (r.error || r.code), true);
            if (ME) ME.logo_version = r.logo_version;
            try { localStorage.setItem('logo_cache', JSON.stringify({ v: r.logo_version, url })); } catch (e) { /* storage full */ }
            if (logoBox) logoBox.useUpload(url);
            msg('Logo saved. Every admin will see it.');
          } catch (e) {
            msg('Could not save the logo: ' + e.message, true);
          }
        };
        rd.readAsDataURL(f);
      } });
      const remove = el('button', { className: 'alt small', textContent: 'Remove', onclick: async () => {
        const r = await api('clearLogo');
        if (!r.success) return msg('Could not remove the logo: ' + (r.error || r.code), true);
        localStorage.removeItem('logo_cache');
        if (ME) ME.logo_version = 0;
        if (logoBox) logoBox.useFiles();
        msg('Logo removed.');
      } });
      logoRow = row('Logo (shared with every admin)', el('div', {}, file, el('div', { className: 'row2' }, upload, remove), el('div', { className: 'note', textContent: 'PNG, SVG, JPEG, WebP or GIF, up to 512 KB. Only global admins can change it.' })));
    }

    const box = el('div', { className: 'modal' },
      el('h2', { textContent: 'Appearance' }),
      el('div', { className: 'note', textContent: 'Saved in this browser only, except the logo.' }),
      row('Theme', theme), row('Accent color', sw), row('Sidebar color', sideRow), logoRow, row('Logo background', logoBg), row('Row spacing', density), row('Text size', size), row('Empty readings', nulls), row('Dashboard name', brand),
      el('div', { className: 'tools' },
        el('button', { textContent: 'Done', onclick: close }),
        el('button', { className: 'alt', textContent: 'Reset to default', onclick: () => { localStorage.removeItem(PREF_KEY); location.reload(); } })));
    const bg = el('div', { className: 'modal-bg', id: 'appearance' }, box);
    bg.onclick = (e) => { if (e.target === bg) close(); };
    document.body.append(bg);
    mark();
  }

  let token = sessionStorage.getItem('admin_token') || '';
  let csrf = sessionStorage.getItem('csrf') || '';
  const toLogin = () => {
    sessionStorage.removeItem('admin_token');
    sessionStorage.removeItem('csrf');
    location.href = 'login.html?next=' + encodeURIComponent(location.pathname.split('/').pop() || './');
  };

  let stepupPromise = null;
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
      (async () => {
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
      document.body.append(el('div', { className: 'modal-bg', id: 'stepup' }, box));
      code.focus();
    });
    stepupPromise = p;
    p.then(() => { stepupPromise = null; });
    return p;
  }

  async function api(action, params, retried) {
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
    const out = await r.json();
    if (out && out.code === 'stepup_required' && !retried && csrf && (await askStepup())) return api(action, params, true);
    return out;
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
  const ago = (v) => {
    if (!v) return 'never';
    const s = Math.max(0, Math.round((Date.now() - Number(v)) / 1000));
    if (s < 60) return 'just now';
    if (s < 3600) return Math.floor(s / 60) + ' min ago';
    if (s < 86400) return Math.floor(s / 3600) + ' h ago';
    return Math.floor(s / 86400) + ' d ago';
  };

  const NAV = [
    { id: 'devices', label: 'Devices', href: './', perm: 'devices.view' },
    { id: 'enrollment', label: 'New devices', href: 'enrollment.html', perm: 'devices.view', reviewer: true },
    { id: 'policy', label: 'Policy', href: 'policy.html', perm: 'policy.view' },
    { id: 'tickets', label: 'Tickets', href: 'tickets.html', perm: 'tickets.view' },
    { id: 'audit', label: 'Audit log', href: 'audit.html', perm: 'audit.view' },
    { id: 'admins', label: 'Admins', href: 'admins.html', perm: 'admins.manage' }
  ];
  const allowed = (perm) => !ME || !ME.success || ME.permissions.includes('*') || ME.permissions.includes(perm);

  // Logo: an uploaded logo (shared, stored on the server) wins. Otherwise logo.svg or logo.png in dashboard-server/public.
  // The slot stays hidden when there is neither.
  function makeLogo() {
    const box = el('div', { className: 'logo' });
    const img = el('img', { alt: '' });
    const files = ['logo.svg', 'logo.png'];
    let n = 0;
    img.onload = () => {
      box.style.display = 'block';
      let icon = $('link[rel=icon]');
      if (!icon) {
        icon = el('link', { rel: 'icon' });
        document.head.append(icon);
      }
      icon.href = img.src;
    };
    img.onerror = () => {
      n += 1;
      if (n < files.length) img.src = files[n]; else box.style.display = 'none';
    };
    box.useUpload = (url) => { n = files.length; img.src = url; };
    box.useFiles = () => { n = 0; box.style.display = 'none'; img.src = files[0]; };
    box.append(img);
    logoBox = box;
    box.useFiles();
    return box;
  }

  async function loadLogo() {
    if (!ME || !ME.success || !logoBox) return;
    const v = Number(ME.logo_version) || 0;
    if (!v) return;
    let cached = null;
    try { cached = JSON.parse(localStorage.getItem('logo_cache') || 'null'); } catch (e) { cached = null; }
    if (cached && cached.v === v && cached.url) {
      logoBox.useUpload(cached.url);
      return;
    }
    try {
      const r = await api('getLogo');
      if (r && r.success && r.data_url) {
        try { localStorage.setItem('logo_cache', JSON.stringify({ v, url: r.data_url })); } catch (e) { /* storage full */ }
        logoBox.useUpload(r.data_url);
      }
    } catch (e) { /* the file-based logo stays */ }
  }

  async function boot(active, title) {
    const page = $('#page');
    const nav = el('nav');
    const me = el('div', { className: 'me' });
    const side = el('aside', { className: 'side' }, makeLogo(), el('div', { className: 'brand', textContent: loadPrefs().brand || DEFAULTS.brand }), nav, me);
    const top = el('header', { className: 'top' }, el('h1', { textContent: title }), el('div', { className: 'grow' }), el('div', { id: 'top-actions' }));
    document.body.prepend(el('div', { className: 'shell' }, side, el('div', { className: 'content' }, top, page)));
    applyLogo();
    try { ME = await api('whoami'); } catch (e) { ME = null; }
    loadLogo();
    for (const n of NAV) {
      if (n.id === active || (allowed(n.perm) && (!n.reviewer || (ME && ME.success && ME.reviewer)))) {
        const badge = el('span', { id: 'navcount-' + n.id, hidden: true, style: 'margin-left:8px;padding:1px 8px;border-radius:10px;background:rgba(255,255,255,.25);font-size:12px;font-weight:600' });
        nav.append(el('a', { href: n.href, className: n.id === active ? 'on' : '' }, el('span', { textContent: n.label }), badge));
      }
    }
    if (ME && ME.success) {
      me.append(el('b', { textContent: ME.name }), ME.role + (ME.scope.all ? '' : ' (limited scope)'));
    }
    me.append(el('br'), el('button', { className: 'ghost small', textContent: 'Appearance', onclick: openAppearance }));
    me.append(el('button', { className: 'ghost small', textContent: 'Account', onclick: () => { location.href = 'account.html'; } }));
    if (csrf || sessionStorage.getItem('admin_token')) {
      me.append(el('button', { className: 'ghost small', textContent: 'Sign out', onclick: async () => {
        try {
          await fetch('/admin/auth/logout', { method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': csrf }, body: '{}' });
        } catch (e) { /* leaving anyway */ }
        toLogin();
      } }));
    }
    api('getServerInfo').then((si) => {
      if (!si || !si.success || !si.version) return;
      const v = String(si.version);
      const pretty = (x) => x.slice(0, 4) + '-' + x.slice(4, 6) + '-' + x.slice(6, 8) + ' #' + x.slice(8);
      me.append(el('div', { className: 'note', style: 'margin-top:8px;font-size:11px;color:inherit;opacity:.75', title: si.commit ? 'Commit ' + si.commit : '', textContent: 'Version ' + pretty(v) }));
      const u = si.update;
      if (u && u.available) {
        me.append(el('div', { className: 'pill warn', style: 'margin-top:4px', textContent: 'Update available: ' + pretty(String(u.latest)) }));
        if (!sessionStorage.getItem('update_told')) {
          sessionStorage.setItem('update_told', '1');
          msg('A newer dashboard version is available (' + pretty(String(u.latest)) + '). You are on ' + pretty(v) + '.');
        }
      }
    }).catch(() => { /* the version line is optional */ });
    const auditBanner = el('div', { id: 'auditbanner', hidden: true, style: 'padding:18px 22px;font-size:18px;font-weight:700;line-height:1.4;color:#fff;border-bottom:4px solid rgba(0,0,0,.35)' });
    const contentBox = page.parentNode;
    contentBox.insertBefore(auditBanner, contentBox.firstChild);
    const checkAudit = () => api('getAuditStatus').then((r) => {
      if (!r || !r.success || r.level === 'ok') { auditBanner.hidden = true; return; }
      const why = Array.isArray(r.reasons) && r.reasons.length ? ' - ' + r.reasons.join('; ') : '';
      if (r.level === 'full' && r.blocked) {
        auditBanner.style.background = '#b91c1c';
        auditBanner.textContent = 'AUDIT LOG FULL: remote sessions, terminals, commands, password changes and other changes are blocked until space is freed' + why + '. Ask a global admin to free space or review the audit settings.';
      } else if (r.level === 'full') {
        auditBanner.style.background = '#c2410c';
        auditBanner.textContent = 'AUDIT LOG FULL: actions are still allowed because the server is set to continue, but they may not be recorded' + why + '. Free space now.';
      } else {
        auditBanner.style.background = '#b45309';
        auditBanner.textContent = 'Audit storage is nearly full' + why + '. Actions will be blocked if it fills up.';
      }
      auditBanner.hidden = false;
    }).catch(() => { /* the banner is optional */ });
    checkAudit();
    setInterval(checkAudit, 60000);
    if (!location.pathname.endsWith('enrollment.html')) {
      const waitBanner = el('div', { id: 'waitbanner', hidden: true, style: 'padding:12px 22px;font-size:15px;font-weight:600;color:#fff;background:#b45309;cursor:pointer' });
      waitBanner.onclick = () => { location.href = 'enrollment.html'; };
      contentBox.insertBefore(waitBanner, contentBox.firstChild);
      const checkWaiting = () => api('getEnrollmentStatus').then((r) => {
        if (!r || !r.success || !r.reviewer || !r.waiting) { waitBanner.hidden = true; return; }
        waitBanner.textContent = r.waiting + (r.waiting === 1 ? ' new device is' : ' new devices are') + ' waiting for approval. Click to review.';
        waitBanner.hidden = false;
      }).catch(() => { /* the banner is optional */ });
      checkWaiting();
      setInterval(checkWaiting, 60000);
    }
    const setCount = (id, n, tip, warn) => {
      const s = document.getElementById('navcount-' + id);
      if (!s) return;
      if (n == null) { s.hidden = true; return; }
      s.textContent = String(n);
      s.title = tip || '';
      s.style.background = warn ? '#b45309' : 'rgba(255,255,255,.25)';
      s.hidden = false;
    };
    const refreshCounts = () => {
      if (!allowed('devices.view')) return null;
      return api('getCounts').then((r) => {
        if (!r || !r.success) return;
        setCount('devices', r.devices, r.online + ' online of ' + r.devices);
        setCount('enrollment', r.waiting > 0 ? r.waiting : null, r.waiting + ' waiting for approval', true);
      }).catch(() => { /* the counts are optional */ });
    };
    window.refreshNavCounts = refreshCounts;
    refreshCounts();
    setInterval(refreshCounts, 15000);
    document.addEventListener('visibilitychange', () => { if (!document.hidden) refreshCounts(); });
    // When an admin changes this account's role, scope or reviewer status, offer a reload instead of leaving a stale menu.
    const accessKey = (m) => JSON.stringify([m && m.role, m && m.reviewer, m && m.permissions, m && m.scope]);
    const accessAtLoad = accessKey(ME);
    const accessBanner = el('div', { hidden: true, textContent: 'Your access was changed. Click to reload this page.', style: 'padding:12px 22px;font-size:15px;font-weight:600;color:#fff;background:#1d4ed8;cursor:pointer' });
    accessBanner.onclick = () => location.reload();
    contentBox.insertBefore(accessBanner, contentBox.firstChild);
    setInterval(() => api('whoami').then((m) => { if (m && m.success && accessKey(m) !== accessAtLoad) accessBanner.hidden = false; }).catch(() => { /* try again next time */ }), 60000);
    return ME;
  }

  window.UI = { $, el, api, msg, field, when, ago, boot, allowed, stepup: askStepup, pref: (k) => loadPrefs()[k] };
})();
