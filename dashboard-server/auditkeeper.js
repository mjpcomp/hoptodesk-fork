'use strict';
// Audit safeguards and logging:
//  - copies the console output into a log file that rotates by size (settings: "logging" in security.json)
//  - moves audit rows older than the retention period into compressed archive files (setting: "audit")
//  - watches database size and free disk space; when the audit log is full it blocks risky actions (default)
//    or lets them continue (audit.when_full = "continue"), and shows a banner either way.
// Loaded before admins.js (which enforces permissions); call guard() after admins.js has loaded.
const fs = require('fs');
const path = require('path');
const util = require('util');
const zlib = require('zlib');

const MB = 1024 * 1024;
const DAY = 86400000;
const DEFAULTS = () => ({
  audit: { retention_days: 365, archive_dir: 'audit-archive', max_db_mb: 2048, reserve_percent: 10, min_free_mb: 500, when_full: 'block' },
  logging: { file: true, dir: 'logs', max_mb: 10, keep: 10 }
});
const READ_OPS = new Set([
  'get_system_info', 'disk_usage', 'list_processes', 'network_info', 'get_service_logs', 'ping_test',
  'installed_software', 'get_security_posture', 'list_services', 'get_event_logs', 'get_connection_history'
]);
// Actions that change something or start a session. They are refused while the audit log is full (unless told to continue).
const SENSITIVE = [
  'getConnectionLink', 'recordTerminal', 'backstage', 'runCommand', 'mcp',
  'setPassword', 'setPasswordMany', 'savePassword', 'clearPassword', 'revealPassword',
  'deleteDevice', 'setDeviceName', 'setPolicy', 'setGlobalPolicy', 'setNetwork',
  'saveGroup', 'deleteGroup', 'setDeviceGroup', 'addDeviceToGroup', 'removeDeviceFromGroup', 'addDevicesToGroup', 'removeDevicesFromGroup',
  'saveAdmin', 'deleteAdmin', 'createAdminToken', 'revokeAdminToken', 'saveRole', 'deleteRole', 'saveAdminSettings'
];
const mb = (n) => Math.round((n / MB) * 10) / 10;

function loadSettings(file) {
  const cfg = DEFAULTS();
  const warnings = [];
  let raw;
  try { raw = fs.readFileSync(file, 'utf8'); } catch (e) {
    return { ok: e.code === 'ENOENT', cfg, warnings: e.code === 'ENOENT' ? [] : ['cannot read ' + file + ': ' + e.message] };
  }
  let j;
  try { j = JSON.parse(raw); } catch (e) { return { ok: false, cfg, warnings: ['invalid JSON: ' + e.message] }; }
  if (!j || typeof j !== 'object' || Array.isArray(j)) return { ok: false, cfg, warnings: ['the file must contain a JSON object'] };
  for (const sec of ['audit', 'logging']) {
    if (j[sec] !== undefined && (!j[sec] || typeof j[sec] !== 'object' || Array.isArray(j[sec]))) warnings.push(sec + ' must be an object, using defaults');
  }
  const sect = (s) => (j[s] && typeof j[s] === 'object' && !Array.isArray(j[s]) ? j[s] : {});
  const num = (sec, key, lo, hi, int) => {
    const v = sect(sec)[key];
    if (v === undefined) return;
    if (typeof v !== 'number' || !Number.isFinite(v) || v < lo || v > hi || (int && !Number.isInteger(v))) {
      warnings.push(sec + '.' + key + ' must be ' + (int ? 'a whole ' : 'a ') + 'number from ' + lo + ' to ' + hi + ', using ' + cfg[sec][key]);
      return;
    }
    cfg[sec][key] = v;
  };
  const dir = (sec, key) => {
    const v = sect(sec)[key];
    if (v === undefined) return;
    if (typeof v !== 'string' || !v.trim() || v.length > 260 || /[\u0000-\u001f]/.test(v)) { warnings.push(sec + '.' + key + ' must be a folder path, using ' + cfg[sec][key]); return; }
    cfg[sec][key] = v.trim();
  };
  num('audit', 'retention_days', 30, 3650, true);
  num('audit', 'max_db_mb', 1, 1048576);
  num('audit', 'reserve_percent', 0, 100);
  num('audit', 'min_free_mb', 0, 1048576);
  dir('audit', 'archive_dir');
  const wf = sect('audit').when_full;
  if (wf !== undefined) {
    if (wf === 'block' || wf === 'continue') cfg.audit.when_full = wf;
    else warnings.push('audit.when_full must be "block" or "continue", using block');
  }
  num('logging', 'max_mb', 1, 1024);
  num('logging', 'keep', 1, 100, true);
  dir('logging', 'dir');
  const f = sect('logging').file;
  if (f !== undefined) {
    if (typeof f === 'boolean') cfg.logging.file = f;
    else warnings.push('logging.file must be true or false, using true');
  }
  return { ok: true, cfg, warnings };
}

module.exports = function install(ctx) {
  const { db, adminActions, now } = ctx;
  const env = process.env;
  const CONFIG_FILE = path.resolve(env.SECURITY_CONFIG || path.join(__dirname, 'security.json'));
  const DB_PATH = path.resolve(env.DB_PATH || './dashboard.db');
  const resolveDir = (d) => (path.isAbsolute(d) ? d : path.join(__dirname, d));
  let cfg = DEFAULTS();
  let stamp = null;

  // ---- Log file with rotation ----
  const lg = { file: '', size: 0 };
  const logFile = () => path.join(resolveDir(cfg.logging.dir), 'dashboard.log');
  function rotateLogs() {
    const f = lg.file;
    const keep = cfg.logging.keep;
    try { fs.unlinkSync(f + '.' + keep); } catch (e) { /* none that old */ }
    for (let i = keep - 1; i >= 1; i--) { try { fs.renameSync(f + '.' + i, f + '.' + (i + 1)); } catch (e) { /* gap */ } }
    try { fs.renameSync(f, f + '.1'); } catch (e) { /* nothing to rotate */ }
    lg.size = 0;
  }
  function trimLogs() {
    const f = lg.file || logFile();
    let n = 0;
    for (let i = 1; i <= 100; i++) { try { fs.unlinkSync(f + '.' + i); n++; } catch (e) { /* not there */ } }
    return n;
  }
  function writeLog(level, text) {
    if (!cfg.logging.file) return;
    try {
      const f = logFile();
      if (f !== lg.file) {
        fs.mkdirSync(path.dirname(f), { recursive: true });
        lg.file = f;
        try { lg.size = fs.statSync(f).size; } catch (e) { lg.size = 0; }
      }
      const buf = Buffer.from(new Date().toISOString() + ' ' + level + ' ' + text + '\n');
      if (lg.size + buf.length > cfg.logging.max_mb * MB) rotateLogs();
      fs.appendFileSync(f, buf);
      lg.size += buf.length;
    } catch (e) { /* logging must never stop the server */ }
  }
  for (const level of ['log', 'warn', 'error']) {
    const orig = console[level].bind(console);
    console[level] = (...a) => { orig(...a); writeLog(level.toUpperCase(), util.format(...a)); };
  }

  // ---- Settings ----
  const auditRow = (user, deviceId, action, detail, result) => {
    try {
      db.prepare('INSERT INTO audit (at, user, device_id, action, detail, result) VALUES (?,?,?,?,?,?)')
        .run(now(), String(user || ''), String(deviceId || ''), action, String(detail || '').slice(0, 500), String(result || ''));
      return true;
    } catch (e) { return false; }
  };
  let lastFlat = null;
  const pending = [];
  const flatCfg = (c) => {
    const o = {};
    for (const sec of ['audit', 'logging']) for (const k of Object.keys(c[sec])) o[sec + '.' + k] = c[sec][k];
    return o;
  };
  const record = (action, detail, result) => { if (!auditRow('server', '', action, detail, result)) pending.push([action, detail, result]); };
  function applySettings() {
    let s = 'none';
    try { s = String(fs.statSync(CONFIG_FILE).mtimeMs); } catch (e) { s = 'none'; }
    if (s === stamp) return;
    stamp = s;
    const r = loadSettings(CONFIG_FILE);
    for (const w of r.warnings) console.warn('[audit-config] warning: ' + w);
    if (!r.ok) {
      console.warn('[audit-config] file rejected, keeping the previous settings');
      record('audit_config_rejected', r.warnings.join('; '), 'denied');
      return;
    }
    cfg = r.cfg;
    const cur = flatCfg(cfg);
    const changed = [];
    for (const k of Object.keys(cur)) {
      if (lastFlat && String(lastFlat[k]) !== String(cur[k])) changed.push(k + ' ' + lastFlat[k] + ' -> ' + cur[k]);
    }
    if (lastFlat && !changed.length) {
      console.log('[audit-config] security.json changed, audit and logging settings are the same');
      return;
    }
    console.log('[audit-config] ' + (lastFlat ? 'reloaded' : 'loaded') + ' from ' + CONFIG_FILE + (lastFlat ? '' : ' (defaults apply to anything not set)') + ':');
    for (const k of Object.keys(cur)) {
      const diff = !!lastFlat && String(lastFlat[k]) !== String(cur[k]);
      console.log('[audit-config]   ' + k + ' = ' + cur[k] + (diff ? '   (was ' + lastFlat[k] + ')' : ''));
    }
    console.log('[audit-config]   log file = ' + (cfg.logging.file ? logFile() : '(off)') + ', hard limit = ' + mb(cfg.audit.max_db_mb * MB * (1 + cfg.audit.reserve_percent / 100)) + ' MB');
    const A = cfg.audit;
    const L = cfg.logging;
    const brief = 'keep ' + A.retention_days + ' days, db limit ' + A.max_db_mb + ' MB + ' + A.reserve_percent + '%, min free ' + A.min_free_mb + ' MB, when full ' + A.when_full +
      ', log ' + (L.file ? L.max_mb + ' MB x ' + (L.keep + 1) : 'off');
    record(lastFlat ? 'audit_config_reloaded' : 'audit_config_loaded', (changed.length ? 'changed: ' + changed.join('; ') + ' | ' : '') + brief, 'ok');
    lastFlat = cur;
  }
  applySettings();

  // ---- Retention: archive, then delete ----
  function pruneAudit() {
    const cutoff = now() - cfg.audit.retention_days * DAY;
    let moved = 0;
    try {
      while (moved < 200000) {
        const rows = db.prepare('SELECT * FROM audit WHERE at < ? ORDER BY id LIMIT 2000').all(cutoff);
        if (!rows.length) break;
        const months = new Map();
        for (const r of rows) {
          const d = new Date(Number(r.at));
          const k = d.getUTCFullYear() + '-' + String(d.getUTCMonth() + 1).padStart(2, '0');
          if (!months.has(k)) months.set(k, []);
          months.get(k).push(r);
        }
        const dir = resolveDir(cfg.audit.archive_dir);
        fs.mkdirSync(dir, { recursive: true });
        for (const [k, list] of months) fs.appendFileSync(path.join(dir, 'audit-' + k + '.jsonl.gz'), zlib.gzipSync(list.map((r) => JSON.stringify(r)).join('\n') + '\n'));
        db.prepare('DELETE FROM audit WHERE id <= ? AND at < ?').run(rows[rows.length - 1].id, cutoff);
        moved += rows.length;
      }
    } catch (e) {
      console.warn('[audit] could not archive old entries, nothing was deleted: ' + e.message);
    }
    if (moved) {
      console.log('[audit] archived and removed ' + moved + ' entries older than ' + cfg.audit.retention_days + ' days');
      auditRow('server', '', 'audit_archive', moved + ' entries older than ' + cfg.audit.retention_days + ' days moved to ' + cfg.audit.archive_dir, 'ok');
    }
    return moved;
  }

  // ---- Watching size and free space ----
  const state = { level: 'ok', why: [], used: 0, free: null, soft: 0, hard: 0 };
  function dbBytes() {
    let n = 0;
    try {
      const one = (sql, k) => Number(db.prepare(sql).get()[k]);
      n = (one('PRAGMA page_count', 'page_count') - one('PRAGMA freelist_count', 'freelist_count')) * one('PRAGMA page_size', 'page_size');
    } catch (e) { n = 0; }
    try { n += fs.statSync(DB_PATH + '-wal').size; } catch (e) { /* no WAL file */ }
    return n;
  }
  function freeBytes() {
    try { const s = fs.statfsSync(path.dirname(DB_PATH)); return Number(s.bavail) * Number(s.bsize); } catch (e) { return null; }
  }
  function evaluate() {
    applySettings();
    const A = cfg.audit;
    const used = dbBytes();
    const free = freeBytes();
    const soft = A.max_db_mb * MB;
    const hard = soft * (1 + A.reserve_percent / 100);
    const why = [];
    let level = 'ok';
    if (used >= hard) { level = 'full'; why.push('the database is ' + mb(used) + ' MB, over the hard limit of ' + mb(hard) + ' MB'); }
    else if (used >= soft) { level = 'warn'; why.push('the database is ' + mb(used) + ' MB, over the limit of ' + mb(soft) + ' MB'); }
    if (free !== null && A.min_free_mb > 0) {
      if (free < A.min_free_mb * MB) { level = 'full'; why.push('only ' + mb(free) + ' MB of disk space is free (minimum ' + A.min_free_mb + ' MB)'); }
      else if (free < 2 * A.min_free_mb * MB && level === 'ok') { level = 'warn'; why.push('disk space is getting low: ' + mb(free) + ' MB free'); }
    }
    const was = state.level;
    Object.assign(state, { level, why, used, free, soft, hard });
    if (level !== 'ok') {
      pruneAudit();
      if (level === 'full') {
        const n = trimLogs();
        if (n) console.warn('[audit] emergency: removed ' + n + ' rotated log file(s)');
      }
    }
    if (level !== was) {
      const text = 'audit storage is now ' + level.toUpperCase() + (why.length ? ': ' + why.join('; ') : '') +
        (level === 'full' ? (A.when_full === 'block' ? ' - risky actions are blocked' : ' - actions continue (audit.when_full = continue)') : '');
      (level === 'ok' ? console.log : console.warn)('[audit] ' + text);
      auditRow('server', '', 'audit_storage', text, level === 'ok' ? 'ok' : 'denied');
    }
    return state;
  }
  const blocked = () => state.level === 'full' && cfg.audit.when_full === 'block';

  setTimeout(() => { try { for (const p of pending.splice(0)) auditRow('server', '', p[0], p[1], p[2]); pruneAudit(); evaluate(); } catch (e) { console.warn('[audit] check failed: ' + e.message); } }, 5000).unref();
  setInterval(() => { try { evaluate(); } catch (e) { console.warn('[audit] check failed: ' + e.message); } }, 60000).unref();
  setInterval(() => { try { pruneAudit(); } catch (e) { /* tried again tomorrow */ } }, DAY).unref();

  // ---- Actions ----
  adminActions.getAuditStatus = (i) => {
    const a = i && i._admin;
    const isGlobal = !!(a && a.perms && a.perms.has('*') && a.scope && a.scope.all);
    const out = { success: true, level: state.level, blocked: blocked(), when_full: cfg.audit.when_full };
    if (isGlobal && state.level !== 'ok') {
      Object.assign(out, { reasons: state.why, used_mb: mb(state.used), hard_mb: mb(state.hard), free_mb: state.free === null ? null : mb(state.free), retention_days: cfg.audit.retention_days });
    }
    return out;
  };

  adminActions.recordTerminal = (i) => {
    const id = String(i.device_id || '');
    if (!/^[0-9A-Za-z_.@-]{1,40}$/.test(id)) return { success: false, error: 'invalid device id' };
    const ok = auditRow(i._user, id, 'terminal_open', 'terminal launch requested from the dashboard', 'ok');
    if (!ok && cfg.audit.when_full === 'block') return { success: false, code: 'audit_failed', error: 'the audit entry could not be saved, so the terminal was not opened' };
    return { success: true };
  };

  // Call after admins.js: refuse risky actions while the audit log is full.
  function guard() {
    const text = 'The audit log is full, so actions that start sessions or change things are blocked until space is freed.';
    for (const name of SENSITIVE) {
      const orig = adminActions[name];
      if (typeof orig !== 'function') continue;
      adminActions[name] = async (i) => {
        if (blocked() && (name !== 'backstage' || !READ_OPS.has(String((i && i.operation) || '')))) {
          console.warn('[audit] blocked ' + name + ' by ' + ((i && i._user) || '-') + ' (audit log full)');
          return { success: false, code: 'audit_full', error: text };
        }
        return orig(i);
      };
    }
  }

  return { guard, evaluate, pruneAudit, state: () => state, settings: () => cfg };
};
