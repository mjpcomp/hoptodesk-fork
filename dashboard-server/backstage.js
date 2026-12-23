'use strict';

const READ_OPS = new Set([
  'get_system_info', 'disk_usage', 'list_processes', 'network_info', 'get_service_logs', 'ping_test',
  'installed_software', 'get_security_posture', 'list_services', 'get_event_logs', 'get_connection_history'
]);
const WRITE_OPS = new Set([
  'restart_hoptodesk', 'kill_process', 'flush_dns', 'reboot_device', 'shutdown_device',
  'clear_temp_files', 'run_update_check', 'update_client', 'restart_service'
]);
const INT_ARGS = ['limit', 'lines', 'days', 'count', 'pid'];
const STR_ARGS = ['sort_by', 'host', 'log', 'level', 'process_name'];
const isTrue = (v) => v === true || v === 'true';

module.exports = function install({ db, adminActions, now }) {
  db.exec(`CREATE TABLE IF NOT EXISTS audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT, at INTEGER NOT NULL, user TEXT, device_id TEXT,
    action TEXT, detail TEXT, result TEXT
  )`);
  const audit = (user, deviceId, action, detail, result) => {
    db.prepare('INSERT INTO audit (at, user, device_id, action, detail, result) VALUES (?,?,?,?,?,?)')
      .run(now(), String(user || ''), String(deviceId || ''), action, String(detail || '').slice(0, 500), String(result || ''));
  };

  const rawMcp = adminActions.mcp;

  const unwrap = (r) => {
    if (!r.success) return r;
    const res = r.response || {};
    if (res.error) {
      return { success: false, error: typeof res.error === 'string' ? res.error : (res.error.message || JSON.stringify(res.error)) };
    }
    const c = res.result && res.result.content && res.result.content[0];
    const text = c && c.text;
    if (typeof text !== 'string') return { success: true, result: res.result };
    if (res.result.isError) return { success: false, error: text };
    try { return Object.assign({ success: true }, JSON.parse(text)); } catch (e) { return { success: true, text }; }
  };

  const callTool = (i, name, args) => rawMcp({
    device_id: i.device_id,
    actor: i._user || 'admin',
    payload: { jsonrpc: '2.0', id: Date.now(), method: 'tools/call', params: { name, arguments: args } }
  });

  adminActions.mcp = async (i) => {
    const p = i.payload || {};
    if (typeof p !== 'object' || Array.isArray(p)) return { success: false, error: 'payload must be a single JSON-RPC object' };
    if (/tools\/call/i.test(String(p.method || '')) && process.env.ENABLE_RAW_MCP !== 'true') {
      return { success: false, error: 'raw tools/call is disabled (set ENABLE_RAW_MCP=true); use backstage instead' };
    }
    const r = await rawMcp(i);
    audit(i._user, i.device_id, 'mcp', [p.method, p.params && p.params.name].filter(Boolean).join(' '), r.success ? 'ok' : (r.code || 'error'));
    return r;
  };

  adminActions.backstage = async (i) => {
    const op = String(i.operation || '');
    const write = WRITE_OPS.has(op);
    if (!READ_OPS.has(op) && !write) return { success: false, error: 'operation not allowed: ' + op };
    if (write && !isTrue(i.confirm)) return { success: false, error: 'confirm=true is required for ' + op };
    if (!i.device_id) return { success: false, error: 'device_id required' };
    const args = { operation: op };
    for (const k of INT_ARGS) if (i[k] !== undefined && Number.isFinite(Number(i[k]))) args[k] = Number(i[k]);
    for (const k of STR_ARGS) if (i[k] !== undefined) args[k] = String(i[k]);
    if (i.args && typeof i.args === 'object') Object.assign(args, i.args, { operation: op });
    const out = unwrap(await callTool(i, 'exec_operation', args));
    audit(i._user, i.device_id, 'backstage', op + (i.args ? ' ' + JSON.stringify(i.args) : ''), out.success ? 'ok' : (out.code || out.error || 'error'));
    return out;
  };

  adminActions.runCommand = async (i) => {
    if (process.env.ENABLE_RUN_COMMAND !== 'true') return { success: false, error: 'run_command is disabled (set ENABLE_RUN_COMMAND=true)' };
    if (!isTrue(i.confirm)) return { success: false, error: 'confirm=true is required' };
    if (!i.device_id || typeof i.command !== 'string' || !i.command.trim()) return { success: false, error: 'device_id and command required' };
    const timeout = Math.min(Math.max(Number(i.timeout) || 30, 1), 120);
    const out = unwrap(await callTool(i, 'run_command', { command: i.command, timeout }));
    audit(i._user, i.device_id, 'run_command', i.command, out.success ? 'ok' : (out.code || out.error || 'error'));
    return out;
  };

  adminActions.getAudit = (i) => {
    const per = Math.min(Number(i.per_page) || 100, 1000);
    const rows = i.device_id
      ? db.prepare('SELECT * FROM audit WHERE device_id = ? ORDER BY id DESC LIMIT ?').all(String(i.device_id), per)
      : db.prepare('SELECT * FROM audit ORDER BY id DESC LIMIT ?').all(per);
    return { success: true, audit: rows };
  };
};
