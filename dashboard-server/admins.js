'use strict';
const crypto = require('crypto');

const CATALOG = [
  { key: 'devices.view', label: 'View devices', group: 'Devices' },
  { key: 'devices.rename', label: 'Rename devices', group: 'Devices' },
  { key: 'devices.notes', label: 'Edit device notes', group: 'Devices' },
  { key: 'devices.wake', label: 'Wake devices', group: 'Devices' },
  { key: 'devices.delete', label: 'Remove devices', group: 'Devices' },
  { key: 'devices.invite', label: 'Create invite codes (unrestricted admins only)', group: 'Devices' },
  { key: 'remote.connect', label: 'Start remote sessions', group: 'Remote access' },
  { key: 'remote.files', label: 'Start file transfers', group: 'Remote access' },
  { key: 'remote.saved_password', label: 'Connect with the stored password', group: 'Remote access' },
  { key: 'passwords.manage', label: 'Change or store device passwords', group: 'Remote access' },
  { key: 'passwords.reveal', label: 'View stored device passwords', group: 'Remote access' },
  { key: 'backstage.read', label: 'Backstage read-only operations', group: 'Backstage' },
  { key: 'backstage.write', label: 'Backstage operations that change the device', group: 'Backstage' },
  { key: 'backstage.command', label: 'Run arbitrary commands', group: 'Backstage' },
  { key: 'backstage.raw', label: 'Raw MCP access', group: 'Backstage' },
  { key: 'policy.view', label: 'View policies and groups', group: 'Policy and network' },
  { key: 'policy.global', label: 'Edit the global policy (unrestricted admins only)', group: 'Policy and network' },
  { key: 'policy.groups', label: 'Edit group policies (creating or deleting groups needs an unrestricted admin)', group: 'Policy and network' },
  { key: 'policy.assign', label: 'Move devices between groups', group: 'Policy and network' },
  { key: 'policy.device', label: 'Edit per-device policy overrides', group: 'Policy and network' },
  { key: 'network.manage', label: 'Change network settings (all devices needs an unrestricted admin)', group: 'Policy and network' },
  { key: 'tickets.view', label: 'View tickets', group: 'Tickets' },
  { key: 'tickets.reply', label: 'Reply to tickets and change status', group: 'Tickets' },
  { key: 'tickets.delete', label: 'Delete tickets', group: 'Tickets' },
  { key: 'tickets.settings', label: 'Ticket branding and webhook settings (unrestricted admins only)', group: 'Tickets' },
  { key: 'audit.view', label: 'View the audit log', group: 'Administration' },
  { key: 'admins.manage', label: 'Manage admins and roles (unrestricted admins only)', group: 'Administration' }
];
const KEYS = new Set(CATALOG.map((c) => c.key));
const PRESETS = [
  { name: 'Technician', permissions: ['devices.view', 'devices.rename', 'devices.wake', 'remote.connect', 'remote.files', 'remote.saved_password', 'backstage.read', 'policy.view', 'tickets.view', 'tickets.reply'] },
  { name: 'Helpdesk', permissions: ['devices.view', 'remote.connect', 'remote.files', 'tickets.view', 'tickets.reply'] },
  { name: 'Read-only', permissions: ['devices.view', 'policy.view', 'tickets.view'] }
];
const READ_OPS = new Set([
  'get_system_info', 'disk_usage', 'list_processes', 'network_info', 'get_service_logs', 'ping_test',
  'installed_software', 'get_security_posture', 'list_services', 'get_event_logs', 'get_connection_history'
]);
const RESERVED = new Set(['token', 'anonymous', 'server', 'device', 'system']);
const sha = (s) => crypto.createHash('sha256').update(String(s)).digest('hex');
const str = (v, max) => String(v == null ? '' : v).trim().slice(0, max);
const isTrue = (v) => v === true || v === 'true';
const fail = (error) => ({ success: false, error });
const cleanName = (s) => s.length > 0 && !s.split('').some((ch) => ch.charCodeAt(0) < 32);

module.exports = function install({ db, auth, adminActions, parse, now, enrollment }) {
  db.exec(`
    CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS audit (
      id INTEGER PRIMARY KEY AUTOINCREMENT, at INTEGER NOT NULL, user TEXT, device_id TEXT,
      action TEXT, detail TEXT, result TEXT
    );
    CREATE TABLE IF NOT EXISTS policy_groups (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL UNIQUE, policy TEXT NOT NULL DEFAULT '{}');
    CREATE TABLE IF NOT EXISTS device_group_map (device_id TEXT PRIMARY KEY, group_id INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS roles (
      id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT COLLATE NOCASE NOT NULL UNIQUE,
      kind TEXT NOT NULL DEFAULT 'custom', permissions TEXT NOT NULL DEFAULT '[]'
    );
    CREATE TABLE IF NOT EXISTS admins (
      id INTEGER PRIMARY KEY AUTOINCREMENT, display_name TEXT COLLATE NOCASE NOT NULL UNIQUE,
      identity TEXT UNIQUE, role_id INTEGER NOT NULL, scope_all INTEGER NOT NULL DEFAULT 1,
      groups TEXT NOT NULL DEFAULT '[]', ungrouped INTEGER NOT NULL DEFAULT 0, token_hash TEXT UNIQUE,
      active INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL, last_seen INTEGER
    );
  `);
  db.prepare(`INSERT OR IGNORE INTO roles (name, kind, permissions) VALUES ('Global admin', 'global', '["*"]')`).run();
  for (const p of PRESETS) db.prepare(`INSERT OR IGNORE INTO roles (name, kind, permissions) VALUES (?, 'preset', ?)`).run(p.name, JSON.stringify(p.permissions));

  const globalRoleId = () => db.prepare(`SELECT id FROM roles WHERE kind = 'global'`).get().id;
  for (const e of String(process.env.BOOTSTRAP_ADMINS || '').split(',').map((s) => s.trim().toLowerCase()).filter(Boolean)) {
    const have = db.prepare('SELECT 1 AS x FROM admins WHERE identity = ? OR display_name = ?').get(e, e);
    if (!have) db.prepare('INSERT INTO admins (display_name, identity, role_id, scope_all, created_at) VALUES (?,?,?,1,?)').run(e, e, globalRoleId(), now());
  }

  const audit = (user, deviceId, action, detail, result) => {
    db.prepare('INSERT INTO audit (at, user, device_id, action, detail, result) VALUES (?,?,?,?,?,?)')
      .run(now(), String(user || ''), String(deviceId || ''), action, String(detail || '').slice(0, 500), String(result || ''));
  };

  const getSettings = () => {
    const r = db.prepare(`SELECT value FROM settings WHERE key = 'admin_settings'`).get();
    const s = r ? (parse(r.value) || {}) : {};
    return { shared_token_name: str(s.shared_token_name, 60) || 'Support', shared_token_enabled: s.shared_token_enabled !== false };
  };
  const putSettings = (s) => db.prepare(`INSERT INTO settings (key, value) VALUES ('admin_settings', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value`)
    .run(JSON.stringify(s));
  const sharedName = () => getSettings().shared_token_name;
  const activeGlobalCount = () => db.prepare(`SELECT COUNT(*) AS n FROM admins a JOIN roles r ON r.id = a.role_id WHERE a.active = 1 AND r.kind = 'global'`).get().n;

  // Sign-in: personal tokens, the shared token, and proxy or Cloudflare Access identities all end up as a display name.
  const origAuth = auth.authenticate;
  auth.authenticate = async (req) => {
    const h = req.get('authorization') || '';
    if (h.startsWith('Bearer ')) {
      const row = db.prepare('SELECT id, display_name FROM admins WHERE token_hash = ? AND active = 1').get(sha(h.slice(7)));
      if (row) {
        db.prepare('UPDATE admins SET last_seen = ? WHERE id = ?').run(now(), row.id);
        return { ok: true, user: row.display_name };
      }
    }
    const a = await origAuth(req);
    if (!a.ok) return a;
    if (a.user === 'token') return getSettings().shared_token_enabled ? { ok: true, user: sharedName() } : { ok: false };
    if (a.user === 'anonymous' && auth.mode === 'none') return a;
    const row = db.prepare('SELECT id, display_name FROM admins WHERE identity = ? AND active = 1').get(String(a.user).toLowerCase());
    if (!row) return { ok: false };
    db.prepare('UPDATE admins SET last_seen = ? WHERE id = ?').run(now(), row.id);
    return { ok: true, user: row.display_name };
  };

  const synthetic = (name, shared) => ({
    id: 0, name, role: 'Global admin', perms: new Set(['*']), scope: { all: true, groups: new Set(), ungrouped: true }, shared: !!shared, reviewer: true
  });
  function adminFor(name) {
    name = String(name || '');
    if (name === sharedName()) return synthetic(name, true);
    if (name === 'anonymous' && auth.mode === 'none') return synthetic(name, false);
    const row = db.prepare(`SELECT a.*, r.name AS role_name, r.kind AS role_kind, r.permissions AS role_perms
      FROM admins a JOIN roles r ON r.id = a.role_id WHERE a.display_name = ? AND a.active = 1`).get(name);
    if (!row) return null;
    const isGlobal = row.role_kind === 'global';
    return {
      id: row.id, name: row.display_name, role: row.role_name, shared: false,
      reviewer: isGlobal || !!(enrollment && enrollment.isReviewer(row.display_name)),
      perms: new Set(isGlobal ? ['*'] : (parse(row.role_perms) || [])),
      scope: { all: isGlobal || !!row.scope_all, groups: new Set((parse(row.groups) || []).map(Number)), ungrouped: isGlobal || !!row.ungrouped }
    };
  }

  const can = (a, perm) => a.perms.has('*') || a.perms.has(perm);
  const groupsOf = (id) => db.prepare('SELECT group_id FROM device_group_map WHERE device_id = ?').all(String(id)).map((r) => r.group_id);
  // A device in several groups is visible to anyone who holds any one of them.
  const deviceAllowed = (a, id) => {
    // Devices in the new-device quarantine are visible only to global admins and the named reviewers.
    if (enrollment && enrollment.isQuarantined(id)) return !!a.reviewer;
    if (a.scope.all) return true;
    const gs = groupsOf(id);
    return gs.length === 0 ? a.scope.ungrouped : gs.some((g) => a.scope.groups.has(g));
  };
  const groupAllowed = (a, gid) => a.scope.all || a.scope.groups.has(Number(gid));

  // Stored connection passwords only go into the link for admins who hold remote.saved_password.
  const origLink = adminActions.getConnectionLink;
  if (origLink) {
    adminActions.getConnectionLink = (i) => {
      const type = i.type === 'filetransfer' ? 'filetransfer' : 'connect';
      if (!can(i._admin, 'remote.saved_password')) {
        const id = String(i.device_id || '');
        if (!/^[0-9A-Za-z_.@-]{1,40}$/.test(id)) return fail('invalid device id');
        audit(i._user, id, 'connection_link', 'connect without the stored password', 'ok');
        return { success: true, url: 'hoptodesk://' + type + '/' + encodeURIComponent(id), with_password: false };
      }
      return origLink(i);
    };
  }

  // Admin management actions.
  adminActions.whoami = (i) => {
    const a = i._admin;
    const groups = [...a.scope.groups].map((id) => {
      const g = db.prepare('SELECT name FROM policy_groups WHERE id = ?').get(id);
      return { id, name: g ? g.name : 'group ' + id };
    });
    return { success: true, name: a.name, role: a.role, shared: a.shared, reviewer: !!a.reviewer, permissions: a.perms.has('*') ? ['*'] : [...a.perms], scope: { all: a.scope.all, groups, ungrouped: a.scope.ungrouped } };
  };

  adminActions.listAdmins = () => {
    const rows = db.prepare('SELECT a.*, r.name AS role_name FROM admins a JOIN roles r ON r.id = a.role_id ORDER BY a.display_name').all();
    return {
      success: true,
      admins: rows.map((r) => ({
        id: r.id, display_name: r.display_name, identity: r.identity, role_id: r.role_id, role_name: r.role_name,
        scope_all: !!r.scope_all, groups: (parse(r.groups) || []).map(Number), ungrouped: !!r.ungrouped,
        has_token: !!r.token_hash, active: !!r.active, last_seen: r.last_seen
      })),
      settings: getSettings()
    };
  };

  adminActions.saveAdmin = (i) => {
    const name = str(i.display_name, 60);
    if (!cleanName(name)) return fail('a display name is required');
    if (RESERVED.has(name.toLowerCase()) || name.toLowerCase() === sharedName().toLowerCase()) return fail('that display name is reserved');
    const identity = str(i.identity, 200).toLowerCase() || null;
    const role = db.prepare('SELECT * FROM roles WHERE id = ?').get(Number(i.role_id));
    if (!role) return fail('role not found');
    const groupIds = (Array.isArray(i.groups) ? i.groups : []).map(Number)
      .filter((n) => Number.isInteger(n) && db.prepare('SELECT 1 AS x FROM policy_groups WHERE id = ?').get(n));
    const scopeAll = role.kind === 'global' || isTrue(i.scope_all);
    const active = i.active === undefined ? 1 : (isTrue(i.active) ? 1 : 0);
    const id = i.id ? Number(i.id) : null;
    const before = id ? db.prepare('SELECT a.*, r.kind AS rkind FROM admins a JOIN roles r ON r.id = a.role_id WHERE a.id = ?').get(id) : null;
    if (id && !before) return { success: false, code: 'not_found' };
    const wasGlobal = before && before.rkind === 'global' && before.active;
    if (wasGlobal && !(role.kind === 'global' && active) && activeGlobalCount() <= 1) return fail('at least one active global admin is required');
    try {
      if (id) {
        db.prepare('UPDATE admins SET display_name = ?, identity = ?, role_id = ?, scope_all = ?, groups = ?, ungrouped = ?, active = ? WHERE id = ?')
          .run(name, identity, role.id, scopeAll ? 1 : 0, JSON.stringify(groupIds), isTrue(i.ungrouped) ? 1 : 0, active, id);
      } else {
        db.prepare('INSERT INTO admins (display_name, identity, role_id, scope_all, groups, ungrouped, active, created_at) VALUES (?,?,?,?,?,?,?,?)')
          .run(name, identity, role.id, scopeAll ? 1 : 0, JSON.stringify(groupIds), isTrue(i.ungrouped) ? 1 : 0, active, now());
      }
    } catch (e) {
      return fail('that display name or sign-in email is already used');
    }
    audit(i._user, '', 'save_admin', name + ' role ' + role.name + (scopeAll ? ' all devices' : ' groups ' + groupIds.join(',')), 'ok');
    return { success: true };
  };

  adminActions.deleteAdmin = (i) => {
    const id = Number(i.id);
    const row = db.prepare('SELECT a.*, r.kind AS rkind FROM admins a JOIN roles r ON r.id = a.role_id WHERE a.id = ?').get(id);
    if (!row) return { success: false, code: 'not_found' };
    if (row.rkind === 'global' && row.active && activeGlobalCount() <= 1) return fail('at least one active global admin is required');
    db.prepare('DELETE FROM admins WHERE id = ?').run(id);
    audit(i._user, '', 'delete_admin', row.display_name, 'ok');
    return { success: true };
  };

  adminActions.createAdminToken = (i) => {
    const id = Number(i.id);
    const row = db.prepare('SELECT display_name FROM admins WHERE id = ?').get(id);
    if (!row) return { success: false, code: 'not_found' };
    const token = 'htd_' + crypto.randomBytes(24).toString('hex');
    db.prepare('UPDATE admins SET token_hash = ? WHERE id = ?').run(sha(token), id);
    audit(i._user, '', 'create_admin_token', row.display_name, 'ok');
    return { success: true, token };
  };

  adminActions.revokeAdminToken = (i) => {
    const id = Number(i.id);
    const row = db.prepare('SELECT display_name FROM admins WHERE id = ?').get(id);
    if (!row) return { success: false, code: 'not_found' };
    db.prepare('UPDATE admins SET token_hash = NULL WHERE id = ?').run(id);
    audit(i._user, '', 'revoke_admin_token', row.display_name, 'ok');
    return { success: true };
  };

  adminActions.listRoles = () => {
    const rows = db.prepare('SELECT * FROM roles ORDER BY (kind = \'global\') DESC, name').all();
    return {
      success: true, catalog: CATALOG,
      roles: rows.map((r) => ({
        id: r.id, name: r.name, kind: r.kind, permissions: parse(r.permissions) || [],
        admins: db.prepare('SELECT COUNT(*) AS n FROM admins WHERE role_id = ?').get(r.id).n
      }))
    };
  };

  adminActions.saveRole = (i) => {
    const name = str(i.name, 60);
    if (!cleanName(name)) return fail('a role name is required');
    const perms = Array.isArray(i.permissions) ? [...new Set(i.permissions.map(String))] : [];
    const bad = perms.filter((p) => !KEYS.has(p));
    if (bad.length) return fail('unknown permission: ' + bad.join(', '));
    const id = i.id ? Number(i.id) : null;
    try {
      if (id) {
        const role = db.prepare('SELECT * FROM roles WHERE id = ?').get(id);
        if (!role) return { success: false, code: 'not_found' };
        if (role.kind === 'global') return fail('the Global admin role cannot be edited');
        db.prepare('UPDATE roles SET name = ?, permissions = ? WHERE id = ?').run(name, JSON.stringify(perms), id);
      } else {
        db.prepare(`INSERT INTO roles (name, kind, permissions) VALUES (?, 'custom', ?)`).run(name, JSON.stringify(perms));
      }
    } catch (e) {
      return fail('a role with that name already exists');
    }
    audit(i._user, '', 'save_role', name + ': ' + perms.join(','), 'ok');
    return { success: true };
  };

  adminActions.deleteRole = (i) => {
    const id = Number(i.id);
    const role = db.prepare('SELECT * FROM roles WHERE id = ?').get(id);
    if (!role) return { success: false, code: 'not_found' };
    if (role.kind === 'global') return fail('the Global admin role cannot be deleted');
    if (db.prepare('SELECT COUNT(*) AS n FROM admins WHERE role_id = ?').get(id).n > 0) return fail('the role is still assigned to admins');
    db.prepare('DELETE FROM roles WHERE id = ?').run(id);
    audit(i._user, '', 'delete_role', role.name, 'ok');
    return { success: true };
  };

  adminActions.getAdminSettings = () => ({ success: true, settings: getSettings() });

  adminActions.saveAdminSettings = (i) => {
    const cur = getSettings();
    const name = i.shared_token_name === undefined ? cur.shared_token_name : str(i.shared_token_name, 60);
    if (!cleanName(name) || RESERVED.has(name.toLowerCase())) return fail('that name is not allowed');
    if (db.prepare('SELECT 1 AS x FROM admins WHERE display_name = ?').get(name)) return fail('an admin already uses that name');
    const enabled = i.shared_token_enabled === undefined ? cur.shared_token_enabled : isTrue(i.shared_token_enabled);
    if (!enabled && activeGlobalCount() < 1) return fail('create an active global admin before switching off the shared token');
    putSettings({ shared_token_name: name, shared_token_enabled: enabled });
    audit(i._user, '', 'save_admin_settings', 'shared token ' + (enabled ? 'on' : 'off') + ' as ' + name, 'ok');
    return { success: true };
  };

  // Audit log viewer and CSV export.
  const AUDIT_EXPORT_MAX = 50000;
  const AUDIT_SCAN_MAX = 200000;
  const AUDIT_COLS = 'id, at, user, device_id, action, detail, result';
  const likeArg = (s) => '%' + String(s).replace(/[\\%_]/g, (c) => '\\' + c) + '%';
  function auditFilter(i) {
    const w = [];
    const p = [];
    if (i.user) { w.push("user LIKE ? ESCAPE '\\'"); p.push(likeArg(str(i.user, 80))); }
    if (i.device_id) { w.push('device_id = ?'); p.push(str(i.device_id, 80)); }
    if (i.action) { w.push("action LIKE ? ESCAPE '\\'"); p.push(likeArg(str(i.action, 80))); }
    if (i.result === 'ok') w.push("result = 'ok'");
    else if (i.result === 'denied') w.push("result = 'denied'");
    else if (i.result === 'problem') w.push("result <> 'ok'");
    if (i.q) {
      const l = likeArg(str(i.q, 120));
      w.push("(detail LIKE ? ESCAPE '\\' OR user LIKE ? ESCAPE '\\' OR action LIKE ? ESCAPE '\\' OR device_id LIKE ? ESCAPE '\\')");
      p.push(l, l, l, l);
    }
    const from = Number(i.from);
    const to = Number(i.to);
    if (Number.isFinite(from) && from > 0) { w.push('at >= ?'); p.push(from); }
    if (Number.isFinite(to) && to > 0) { w.push('at <= ?'); p.push(to); }
    return { where: w.length ? ' WHERE ' + w.join(' AND ') : '', params: p };
  }
  function auditQuery(a, i, limit, offset) {
    const f = auditFilter(i);
    if (a.scope.all && (a.reviewer || !enrollment || !enrollment.anyQuarantined())) {
      const total = db.prepare('SELECT COUNT(*) AS n FROM audit' + f.where).get(...f.params).n;
      const rows = db.prepare('SELECT ' + AUDIT_COLS + ' FROM audit' + f.where + ' ORDER BY id DESC LIMIT ? OFFSET ?').all(...f.params, limit, offset);
      return { rows, total, capped: false };
    }
    // A limited admin only sees entries for devices in their scope.
    const base = f.where ? f.where + ' AND id < ?' : ' WHERE id < ?';
    const matched = [];
    let last = Number.MAX_SAFE_INTEGER;
    let scanned = 0;
    let capped = false;
    for (;;) {
      if (scanned >= AUDIT_SCAN_MAX) { capped = true; break; }
      const chunk = db.prepare('SELECT ' + AUDIT_COLS + ' FROM audit' + base + ' ORDER BY id DESC LIMIT 2000').all(...f.params, last);
      if (!chunk.length) break;
      scanned += chunk.length;
      last = chunk[chunk.length - 1].id;
      for (const r of chunk) if (r.device_id ? deviceAllowed(a, r.device_id) : a.scope.all) matched.push(r);
    }
    return { rows: matched.slice(offset, offset + limit), total: matched.length, capped };
  }

  adminActions.searchAudit = (i) => {
    const a = i._admin;
    const per = Math.min(Math.max(Number(i.per_page) || 100, 1), 500);
    const page = Math.max(Number(i.page) || 1, 1);
    const r = auditQuery(a, i, per, (page - 1) * per);
    const out = { success: true, rows: r.rows, total: r.total, page, per_page: per, total_pages: Math.max(Math.ceil(r.total / per), 1), limited: !a.scope.all, capped: r.capped };
    if (a.scope.all) {
      out.actions = db.prepare('SELECT DISTINCT action FROM audit ORDER BY action LIMIT 300').all().map((x) => x.action);
      out.users = db.prepare('SELECT DISTINCT user FROM audit WHERE user <> \'\' ORDER BY user LIMIT 300').all().map((x) => x.user);
    }
    return out;
  };

  adminActions.exportAudit = (i) => {
    const a = i._admin;
    const r = auditQuery(a, i, AUDIT_EXPORT_MAX, 0);
    const summary = r.rows.length + ' rows; filters ' + JSON.stringify({ user: i.user || '', device_id: i.device_id || '', action: i.action || '', result: i.result || '', q: i.q || '', from: i.from || '', to: i.to || '' });
    audit(i._user, '', 'audit_export', summary, 'ok');
    return { success: true, rows: r.rows, total: r.total, truncated: r.total > r.rows.length || r.capped };
  };

  // A limited admin only learns the names of groups in their own scope, wherever a result lists a device's groups.
  const scrubGroups = (a, o) => {
    if (!o || typeof o !== 'object' || a.scope.all) return o;
    if (Array.isArray(o.groups)) o.groups = o.groups.filter((g) => a.scope.groups.has(Number(g.id)));
    if (Array.isArray(o.groups) && 'group_name' in o) o.group_name = o.groups.length ? o.groups.map((g) => g.name).join(', ') : null;
    if (Array.isArray(o.groups) && 'group_id' in o) o.group_id = o.groups.length ? o.groups[0].id : null;
    return o;
  };
  // Scoped views of list style results.
  const scopedList = (a, i) => !i.device_id && (!a.scope.all || (!a.reviewer && !!enrollment && enrollment.anyQuarantined()));
  const RUN = {
    scrub: async (orig, i, a) => {
      const r = await orig(i);
      if (r && r.success) {
        scrubGroups(a, r);
        if (r.device) scrubGroups(a, r.device);
      }
      return r;
    },
    devices: async (orig, i, a) => {
      if (a.scope.all && (a.reviewer || !enrollment || !enrollment.anyQuarantined())) return orig(i);
      const per = Math.min(Number(i.per_page) || 50, 500);
      const page = Math.max(Number(i.page) || 1, 1);
      let all = [];
      let p = 1;
      let pages = 1;
      do {
        const r = await orig(Object.assign({}, i, { page: p, per_page: 500 }));
        if (!r.success) return r;
        all = all.concat(r.devices);
        pages = r.total_pages;
        p++;
      } while (p <= pages);
      all = all.filter((d) => deviceAllowed(a, d.device_id)).map((d) => scrubGroups(a, d));
      return { success: true, devices: all.slice((page - 1) * per, page * per), total: all.length, page, per_page: per, total_pages: Math.max(Math.ceil(all.length / per), 1) };
    },
    audit: async (orig, i, a) => {
      if (!scopedList(a, i)) return orig(i);
      const per = Math.min(Number(i.per_page) || 100, 1000);
      const r = await orig(Object.assign({}, i, { per_page: 1000 }));
      if (!r.success) return r;
      r.audit = r.audit.filter((e) => (e.device_id ? deviceAllowed(a, e.device_id) : a.scope.all)).slice(0, per);
      return r;
    },
    tickets: async (orig, i, a) => {
      if (!scopedList(a, i)) return orig(i);
      const per = Math.min(Number(i.per_page) || 100, 500);
      const r = await orig(Object.assign({}, i, { per_page: 500 }));
      if (!r.success) return r;
      r.tickets = r.tickets.filter((t) => deviceAllowed(a, t.device_id)).slice(0, per);
      return r;
    },
    sockets: async (orig, i, a) => {
      const r = await orig(i);
      if (r.success && scopedList(a, i)) r.sockets = Object.fromEntries(Object.entries(r.sockets).filter(([id]) => deviceAllowed(a, id)));
      return r;
    },
    sessions: async (orig, i, a) => {
      const r = await orig(i);
      if (r.success && scopedList(a, i)) r.sessions = r.sessions.filter((s) => deviceAllowed(a, s.device_id));
      return r;
    },
    groups: async (orig, i, a) => {
      const r = await orig(i);
      if (r.success && !a.scope.all) r.groups = r.groups.filter((g) => a.scope.groups.has(g.id));
      if (r.success && enrollment && !a.reviewer) r.groups = r.groups.filter((g) => g.id !== enrollment.groupId());
      return r;
    }
  };

  const RULES = {
    whoami: { open: true },
    getServerInfo: { open: true },
    getPolicySchema: { open: true },
    getAuditStatus: { open: true },
    recordTerminal: { perm: 'remote.connect', kind: 'device' },
    getDevices: { perm: 'devices.view', run: 'devices' },
    getDeviceDetails: { perm: 'devices.view', kind: 'device', run: 'scrub' },
    getSockets: { perm: 'devices.view', run: 'sockets' },
    getSessions: { perm: 'devices.view', kind: 'device_opt', run: 'sessions' },
    setDeviceName: { perm: 'devices.rename', kind: 'device' },
    saveNote: { perm: 'devices.notes', kind: 'device' },
    deleteDevice: { perm: 'devices.delete', kind: 'device' },
    wakeDevice: { perm: 'devices.wake', kind: 'device' },
    createInvite: { perm: 'devices.invite', kind: 'global' },
    getConnectionLink: { perm: (i) => (i.type === 'filetransfer' ? 'remote.files' : 'remote.connect'), kind: 'device' },
    setPassword: { perm: 'passwords.manage', kind: 'device' },
    setPasswordMany: { perm: 'passwords.manage', kind: 'devices' },
    revealPassword: { perm: 'passwords.reveal', kind: 'device' },
    savePassword: { perm: 'passwords.manage', kind: 'device' },
    clearPassword: { perm: 'passwords.manage', kind: 'device' },
    backstage: { perm: (i) => (READ_OPS.has(String(i.operation)) ? 'backstage.read' : 'backstage.write'), kind: 'device' },
    runCommand: { perm: 'backstage.command', kind: 'device' },
    mcp: { perm: 'backstage.raw', kind: 'device' },
    getAudit: { perm: 'audit.view', kind: 'device_opt', run: 'audit' },
    searchAudit: { perm: 'audit.view', kind: 'device_opt' },
    exportAudit: { perm: 'audit.view', kind: 'device_opt' },
    getEnrollmentStatus: { open: true },
    listQuarantined: { perm: 'devices.view', kind: 'custom' },
    approveDevices: { perm: 'policy.assign', kind: 'custom' },
    listInvites: { perm: 'devices.invite', kind: 'global' },
    revokeInvite: { perm: 'devices.invite', kind: 'global' },
    listInviteDevices: { perm: 'devices.invite', kind: 'global' },
    getEnrollmentSettings: { perm: 'admins.manage', kind: 'global' },
    saveEnrollmentSettings: { perm: 'admins.manage', kind: 'global' },
    testEnrollmentWebhook: { perm: 'admins.manage', kind: 'global' },
    removeDevices: { perm: 'devices.delete', kind: 'custom' },
    quarantineDevices: { perm: 'policy.assign', kind: 'custom' },
    getCounts: { perm: 'devices.view', kind: 'custom' },
    backstageMany: { perm: 'backstage.write', kind: 'custom' },
    wakeDevices: { perm: 'devices.wake', kind: 'custom' },
    getGlobalPolicy: { perm: 'policy.view' },
    getEffectivePolicy: { perm: 'policy.view', kind: 'device', run: 'scrub' },
    setGlobalPolicy: { perm: 'policy.global', kind: 'global' },
    listGroups: { perm: 'policy.view', run: 'groups' },
    saveGroup: { perm: 'policy.groups', kind: 'group_save' },
    deleteGroup: { perm: 'policy.groups', kind: 'global' },
    setDeviceGroup: { perm: 'policy.assign', kind: 'assign', run: 'scrub' },
    addDeviceToGroup: { perm: 'policy.assign', kind: 'assign_group', run: 'scrub' },
    removeDeviceFromGroup: { perm: 'policy.assign', kind: 'assign_group', run: 'scrub' },
    addDevicesToGroup: { perm: 'policy.assign', kind: 'assign_many' },
    removeDevicesFromGroup: { perm: 'policy.assign', kind: 'assign_many' },
    setPolicy: { perm: 'policy.device', kind: 'device' },
    setNetwork: { perm: 'network.manage', kind: 'device_or_global' },
    getTicketSettings: { perm: 'tickets.settings', kind: 'global' },
    saveTicketSettings: { perm: 'tickets.settings', kind: 'global' },
    testWebhook: { perm: 'tickets.settings', kind: 'global' },
    listTickets: { perm: 'tickets.view', kind: 'device_opt', run: 'tickets' },
    getTicket: { perm: 'tickets.view', kind: 'ticket' },
    replyTicket: { perm: 'tickets.reply', kind: 'ticket' },
    setTicketStatus: { perm: 'tickets.reply', kind: 'ticket' },
    deleteTicket: { perm: 'tickets.delete', kind: 'ticket' }
  };
  for (const n of ['listAdmins', 'saveAdmin', 'deleteAdmin', 'createAdminToken', 'revokeAdminToken', 'listRoles', 'saveRole', 'deleteRole', 'getAdminSettings', 'saveAdminSettings']) {
    RULES[n] = { perm: 'admins.manage', kind: 'global' };
  }

  function check(a, rule, i) {
    if (!rule) return a.perms.has('*') && a.scope.all ? null : 'this action is restricted to global admins';
    if (rule.open) return null;
    const perm = typeof rule.perm === 'function' ? rule.perm(i) : rule.perm;
    if (!can(a, perm)) return 'missing permission ' + perm;
    const devId = String(i.device_id || '');
    const outDevice = 'that device is outside your scope';
    const needAll = 'this needs an admin without group restrictions';
    switch (rule.kind) {
      case 'global': return a.scope.all ? null : needAll;
      case 'device': return deviceAllowed(a, devId) ? null : outDevice;
      case 'devices': {
        const ids = Array.isArray(i.device_ids) ? i.device_ids.map(String) : [];
        if (!ids.length || ids.length > 500) return 'select between 1 and 500 devices';
        return ids.every((x) => deviceAllowed(a, x)) ? null : outDevice;
      }
      case 'device_opt': return !i.device_id || deviceAllowed(a, devId) ? null : outDevice;
      case 'device_or_global':
        if (i.device_id) return deviceAllowed(a, devId) ? null : outDevice;
        return a.scope.all ? null : needAll;
      case 'ticket': {
        const t = db.prepare('SELECT device_id FROM tickets WHERE id = ?').get(Number(i.id));
        return !t || deviceAllowed(a, t.device_id) ? null : 'that ticket is outside your scope';
      }
      case 'group_save':
        if (i.id === undefined || i.id === null || i.id === '') return a.scope.all ? null : needAll;
        return groupAllowed(a, i.id) ? null : 'that group is outside your scope';
      case 'assign': {
        if (!deviceAllowed(a, devId)) return outDevice;
        const target = i.group_id;
        if (target === null || target === undefined || target === '') return a.scope.all || a.scope.ungrouped ? null : 'you cannot move devices to ungrouped';
        return groupAllowed(a, target) ? null : 'the target group is outside your scope';
      }
      case 'assign_group':
        if (!deviceAllowed(a, devId)) return outDevice;
        return groupAllowed(a, i.group_id) ? null : 'that group is outside your scope';
      case 'assign_many': {
        const ids = Array.isArray(i.device_ids) ? i.device_ids.map(String) : [];
        if (!ids.length || ids.length > 500) return 'select between 1 and 500 devices';
        if (!ids.every((x) => deviceAllowed(a, x))) return outDevice;
        return groupAllowed(a, i.group_id) ? null : 'that group is outside your scope';
      }
      default: return null;
    }
  }

  // The same refusal repeated by a page that keeps polling is logged once per 10 minutes.
  const lastDenied = new Map();
  const noteDenied = (a, name, devId, err) => {
    const key = a.name + '|' + name + '|' + err + '|' + (devId || '');
    const t = now();
    const prev = lastDenied.get(key);
    if (prev && t - prev < 600000) return;
    lastDenied.set(key, t);
    if (lastDenied.size > 2000) {
      for (const [k, v] of lastDenied) if (t - v >= 600000) lastDenied.delete(k);
      if (lastDenied.size > 2000) lastDenied.clear();
    }
    audit(a.name, devId, 'denied', name + ': ' + err, 'denied');
  };

  // Devices in the new-device quarantine group: nothing is sent to them that carries a secret or changes their configuration.
  const Q_BLOCKED = new Set(['setPassword', 'setPasswordMany', 'setPolicy', 'setNetwork', 'setClientSettings', 'runCommand', 'mcp']);
  const quarantineBlock = (name, i) => {
    if (!enrollment || !enrollment.anyQuarantined()) return null;
    if (name === 'setNetwork' && (i.all === true || i.all === 'true')) return 'devices are waiting in quarantine: approve or remove them before changing the network for all devices';
    const ids = i.device_id ? [String(i.device_id)] : (Array.isArray(i.device_ids) ? i.device_ids.map(String) : []);
    if (!ids.some((x) => enrollment.isQuarantined(x))) return null;
    if (Q_BLOCKED.has(name)) return 'that device is in quarantine: approve it into a group first';
    if (name === 'backstage' && !READ_OPS.has(String(i.operation))) return 'only read-only Backstage operations are allowed on a device in quarantine';
    return null;
  };

  // Wrap every admin action. An action without a rule is restricted to global admins.
  for (const name of Object.keys(adminActions)) {
    const orig = adminActions[name];
    const rule = RULES[name];
    adminActions[name] = async (i) => {
      const a = adminFor(i._user);
      if (!a) return { success: false, code: 'forbidden', error: 'unknown or inactive admin' };
      let err;
      try { err = check(a, rule, i); } catch (e) { err = 'permission check failed'; }
      if (!err) err = quarantineBlock(name, i);
      if (err) {
        noteDenied(a, name, i.device_id, err);
        return { success: false, code: 'forbidden', error: err };
      }
      const input = Object.assign({}, i, { _admin: a });
      const call = (x) => orig(x);
      if (rule && rule.run) return RUN[rule.run](call, input, a);
      return orig(input);
    };
  }
};
