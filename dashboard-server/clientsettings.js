'use strict';

const SWITCHES = [
  'enable-keyboard', 'allow-local-mouse-priority', 'enable-clipboard', 'enable-file-transfer', 'enable-remote-restart',
  'enable-tunnel', 'enable-terminal', 'enable-usb-devices', 'enable-audio', 'direct-server', 'relay-443-only',
  'allow-direct-connections', 'allow-sni', 'enable-lan-discovery', 'allow-remote-config-modification',
  'unattended-access', 'allow-auto-record-incoming', 'allow-new-otp-after-session', 'allow-lock-after-session'
];
const CHOICES = {
  'approve-mode': ['password', 'click'],
  'verification-method': ['use-temporary-password', 'use-permanent-password', 'use-both-passwords', 'both']
};
const ADDRESS = /^[0-9A-Fa-f:.]+(\/[0-9]{1,3})?$/;
const fail = (error, extra) => Object.assign({ success: false, error }, extra || {});
const toBool = (v) => (v === true || v === 'true' ? true : (v === false || v === 'false' ? false : null));
const isTrue = (v) => v === true || v === 'true';

function clean(settings) {
  const out = {};
  const errors = [];
  if (!settings || typeof settings !== 'object' || Array.isArray(settings)) return { out, errors: ['settings object required'] };
  for (const [k, v] of Object.entries(settings)) {
    if (SWITCHES.includes(k)) {
      const b = toBool(v);
      if (b === null) errors.push(k + ' must be true or false'); else out[k] = b;
    } else if (CHOICES[k]) {
      if (CHOICES[k].includes(v)) out[k] = v; else errors.push(k + ' must be one of ' + CHOICES[k].join(', '));
    } else if (k === 'recording-retention-days') {
      const n = Number(v);
      if (Number.isInteger(n) && n >= 0 && n <= 3650) out[k] = n; else errors.push(k + ' must be a whole number from 0 to 3650');
    } else if (k === 'whitelist') {
      const list = Array.isArray(v) ? v.map(String) : null;
      if (list && list.length <= 500 && list.every((e) => ADDRESS.test(e))) out[k] = list;
      else errors.push('whitelist must be a list of IP addresses or CIDR ranges');
    } else {
      errors.push(k + ' cannot be changed from the dashboard');
    }
  }
  return { out, errors };
}

module.exports = function install({ db, adminActions, now }) {
  // Must load after extensions.js (which defines the raw MCP call) and before backstage.js (which wraps it).
  const rawMcp = adminActions.mcp;
  if (!rawMcp) {
    console.warn('clientsettings.js: adminActions.mcp not found, load this module after extensions.js');
    return;
  }
  db.exec(`CREATE TABLE IF NOT EXISTS audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT, at INTEGER NOT NULL, user TEXT, device_id TEXT,
    action TEXT, detail TEXT, result TEXT
  )`);
  const audit = (user, deviceId, action, detail, result) => {
    db.prepare('INSERT INTO audit (at, user, device_id, action, detail, result) VALUES (?,?,?,?,?,?)')
      .run(now(), String(user || ''), String(deviceId || ''), action, String(detail || '').slice(0, 500), String(result || ''));
  };

  const call = (id, actor, method, params) => rawMcp({
    device_id: id,
    actor: actor || 'admin',
    payload: { jsonrpc: '2.0', id: Date.now(), method, params }
  });

  const unwrap = (r) => {
    if (!r.success) return r;
    const res = r.response || {};
    if (res.error) return { success: false, error: typeof res.error === 'string' ? res.error : (res.error.message || JSON.stringify(res.error)) };
    const c = res.result && res.result.content && res.result.content[0];
    const text = c && c.text;
    if (typeof text !== 'string') return { success: true, result: res.result };
    if (res.result.isError) return { success: false, error: text };
    try { return Object.assign({ success: true }, JSON.parse(text)); } catch (e) { return { success: true, text }; }
  };

  const cache = new Map();
  async function findTool(id, actor, kind) {
    let c = cache.get(id);
    if (!c || now() - c.at > 600000) {
      const r = await call(id, actor, 'tools/list', {});
      const tools = r.success && r.response && r.response.result && r.response.result.tools;
      if (!Array.isArray(tools)) return { error: r.code === 'offline' ? 'the device is offline' : 'could not read the tool list of the device', code: r.code };
      c = { at: now(), names: tools.map((t) => t.name) };
      cache.set(id, c);
    }
    const re = kind === 'import' ? /^import[_-]?settings$/i : /^export[_-]?settings$/i;
    const name = c.names.find((n) => re.test(n));
    return name ? { name } : { error: 'this device does not offer the ' + kind + ' settings tool (older client?)' };
  }

  async function applyTo(id, actor, settings) {
    const t = await findTool(id, actor, 'import');
    if (t.error) return fail(t.error, t.code ? { code: t.code } : undefined);
    const r = unwrap(await call(id, actor, 'tools/call', { name: t.name, arguments: { settings } }));
    if (!r.success) return fail(r.error || r.code || 'the device refused the settings');
    return { success: true, applied: r.applied || [], skipped: r.skipped || [], text: r.applied ? undefined : r.text };
  }

  adminActions.getClientSettingsSchema = () => ({
    success: true,
    switches: SWITCHES,
    choices: CHOICES,
    other: { 'recording-retention-days': 'days, 0 to 3650', whitelist: 'list of IP addresses or CIDR ranges, needs confirm' }
  });

  adminActions.getClientSettings = async (i) => {
    const id = String(i.device_id || '');
    if (!id) return fail('device_id required');
    const t = await findTool(id, i._user, 'export');
    if (t.error) return fail(t.error, t.code ? { code: t.code } : undefined);
    const r = unwrap(await call(id, i._user, 'tools/call', { name: t.name, arguments: {} }));
    if (!r.success) return r;
    return { success: true, settings: r.settings || null, text: r.settings ? undefined : r.text };
  };

  adminActions.setClientSettings = async (i) => {
    const ids = Array.isArray(i.device_ids) ? i.device_ids.map(String) : (i.device_id ? [String(i.device_id)] : []);
    if (!ids.length || ids.length > 200) return fail('device_id or device_ids (up to 200) required');
    const { out, errors } = clean(i.settings);
    if (errors.length) return fail(errors.join('; '));
    if (!Object.keys(out).length) return fail('no settings given');
    if (Object.prototype.hasOwnProperty.call(out, 'whitelist') && !isTrue(i.confirm)) {
      return fail('confirm=true is required when changing the whitelist, a wrong list can lock everyone out');
    }
    const results = {};
    for (let n = 0; n < ids.length; n += 10) {
      await Promise.all(ids.slice(n, n + 10).map(async (id) => { results[id] = await applyTo(id, i._user, out); }));
    }
    const ok = Object.values(results).every((r) => r.success);
    audit(i._user, ids.length === 1 ? ids[0] : '', 'client_settings', JSON.stringify(out) + ' on ' + ids.length + ' device(s)', ok ? 'ok' : 'some failed');
    return { success: ok, settings: out, results };
  };
};
