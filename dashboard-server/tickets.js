'use strict';
const crypto = require('crypto');

const PRIORITIES = ['low', 'medium', 'high', 'urgent'];
const STATUSES = ['open', 'in_progress', 'resolved', 'closed'];
const EVENTS = ['ticket.created', 'ticket.customer_reply', 'ticket.staff_reply', 'ticket.status_changed'];
const DEFAULTS = {
  branding: { company_name: '', support_email: '', phone_number: '' },
  webhook: { enabled: false, url: '', secret: '', format: 'json', events: EVENTS.slice() },
  retention_days: 0
};
const iso = (ms) => new Date(Number(ms)).toISOString();
const str = (v, max) => String(v == null ? '' : v).trim().slice(0, max);
const isTrue = (v) => v === true || v === 'true';

module.exports = function install({ db, nsp, adminActions, deviceActions, parse, now }) {
  if (!deviceActions) {
    console.warn('tickets.js: deviceActions is missing from the context, ticket support is disabled');
    return;
  }
  db.exec(`
    CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS audit (
      id INTEGER PRIMARY KEY AUTOINCREMENT, at INTEGER NOT NULL, user TEXT, device_id TEXT,
      action TEXT, detail TEXT, result TEXT
    );
    CREATE TABLE IF NOT EXISTS tickets (
      id INTEGER PRIMARY KEY AUTOINCREMENT, device_id TEXT NOT NULL, device_name TEXT, account_id TEXT,
      user_name TEXT, user_email TEXT, subject TEXT NOT NULL, description TEXT NOT NULL,
      priority TEXT NOT NULL DEFAULT 'medium', status TEXT NOT NULL DEFAULT 'open',
      created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS ticket_messages (
      id INTEGER PRIMARY KEY AUTOINCREMENT, ticket_id INTEGER NOT NULL, author_type TEXT NOT NULL,
      author_name TEXT, message TEXT NOT NULL, created_at INTEGER NOT NULL
    );
  `);

  const audit = (user, deviceId, action, detail, result) => {
    db.prepare('INSERT INTO audit (at, user, device_id, action, detail, result) VALUES (?,?,?,?,?,?)')
      .run(now(), String(user || ''), String(deviceId || ''), action, String(detail || '').slice(0, 500), String(result || ''));
  };

  const getSettings = () => {
    const r = db.prepare(`SELECT value FROM settings WHERE key = 'ticket_settings'`).get();
    const s = r ? (parse(r.value) || {}) : {};
    return {
      branding: Object.assign({}, DEFAULTS.branding, s.branding),
      webhook: Object.assign({}, DEFAULTS.webhook, s.webhook),
      retention_days: Number(s.retention_days) || 0
    };
  };
  const putSettings = (s) => db.prepare(`INSERT INTO settings (key, value) VALUES ('ticket_settings', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value`)
    .run(JSON.stringify(s));

  const sendDevice = (id, event, data) => {
    for (const s of nsp.sockets.values()) if (s.data && s.data.deviceId === id) s.emit(event, data);
  };

  const describe = (event, p) => '[' + event + '] #' + p.ticket.id + ' ' + p.ticket.subject + ' (' + p.ticket.priority + ', ' + p.ticket.status + ') from '
    + ((p.device && p.device.name) || (p.device && p.device.id) || 'unknown device')
    + (p.message ? ': ' + String(p.message.text).slice(0, 300) : '');

  async function deliver(w, event, payload, attempts) {
    const body = JSON.stringify(w.format === 'slack' ? { text: describe(event, payload) } : Object.assign({ event, at: new Date().toISOString() }, payload));
    const headers = { 'Content-Type': 'application/json', 'X-Event': event };
    if (w.secret) headers['X-Signature'] = 'sha256=' + crypto.createHmac('sha256', w.secret).update(body).digest('hex');
    let last = '';
    for (let n = 1; n <= attempts; n++) {
      try {
        const r = await fetch(w.url, { method: 'POST', headers, body, signal: AbortSignal.timeout(10000) });
        if (r.ok) return { ok: true, status: r.status };
        last = 'HTTP ' + r.status;
      } catch (e) {
        last = e.message;
      }
      if (n < attempts) await new Promise((res) => setTimeout(res, n * 2000));
    }
    return { ok: false, error: last };
  }

  function notify(event, payload) {
    const w = getSettings().webhook;
    if (!w.enabled || !w.url || !w.events.includes(event)) return;
    deliver(w, event, payload, 3)
      .then((r) => audit('server', payload.device && payload.device.id, 'webhook', event + ' #' + payload.ticket.id, r.ok ? 'ok' : r.error))
      .catch(() => {});
  }

  const payloadFor = (t, message) => ({
    ticket: { id: t.id, number: t.id, subject: t.subject, description: t.description, priority: t.priority, status: t.status, user_name: t.user_name, user_email: t.user_email },
    device: { id: t.device_id, name: t.device_name },
    message: message || undefined
  });

  const authDevice = (i) => {
    const row = db.prepare('SELECT device_id, device_key, name, computer_name, account_id FROM devices WHERE device_id = ?').get(str(i.device_id, 64));
    if (!row || !i.device_key) return null;
    const a = Buffer.from(String(i.device_key));
    const b = Buffer.from(row.device_key);
    return a.length === b.length && crypto.timingSafeEqual(a, b) ? row : null;
  };
  const ownTicket = (i, dev) => db.prepare('SELECT * FROM tickets WHERE id = ? AND device_id = ?').get(Number(i.ticket_id), dev.device_id);

  const outTicket = (t) => ({
    id: t.id, ticket_number: t.id, title: t.subject, subject: t.subject, status: t.status, priority: t.priority,
    created_at: iso(t.created_at), updated_at: iso(t.updated_at), submitted_by_name: t.user_name || ''
  });
  const outMessage = (m) => ({
    id: m.id, message: m.message, created_at: iso(m.created_at), author_name: m.author_name || '',
    author_type: m.author_type, sender_type: m.author_type, is_staff: m.author_type === 'support', is_customer: m.author_type === 'customer'
  });
  const adminTicket = (t) => Object.assign(outTicket(t), {
    device_id: t.device_id, device_name: t.device_name, user_email: t.user_email, description: t.description
  });

  // Client-facing calls (served on /api, protected by the device key).
  deviceActions.submitTicket = (i) => {
    const id = str(i.device_id, 64);
    const dev = db.prepare('SELECT device_id, account_id, name, computer_name FROM devices WHERE device_id = ?').get(id);
    if (!dev || dev.account_id !== str(i.dashboard_user_id, 64)) return { success: false, error: 'This device is not linked to this dashboard' };
    // A device key that is sent must be right. Whether the client sends one is recorded below.
    const keySent = !!i.device_key;
    if (keySent && !authDevice(i)) return { success: false, error: 'unauthorized', code: 'device_key_invalid' };
    const subject = str(i.subject, 200);
    const description = str(i.description, 10000);
    if (!subject || !description) return { success: false, error: 'Subject and description are required' };
    const pr = str(i.priority, 10).toLowerCase();
    const priority = PRIORITIES.includes(pr) ? pr : 'medium';
    const recent = db.prepare('SELECT COUNT(*) AS n FROM tickets WHERE device_id = ? AND created_at > ?').get(id, now() - 3600000).n;
    if (recent >= 10) return { success: false, error: 'Too many tickets from this device, try again later' };
    const userName = str(i.user_name, 100);
    const t = now();
    const res = db.prepare(`INSERT INTO tickets (device_id, device_name, account_id, user_name, user_email, subject, description, priority, status, created_at, updated_at)
      VALUES (?,?,?,?,?,?,?,?, 'open', ?, ?)`)
      .run(id, str(i.device_name, 100) || dev.name || dev.computer_name || id, dev.account_id, userName, str(i.user_email, 200), subject, description, priority, t, t);
    const tid = Number(res.lastInsertRowid);
    db.prepare('INSERT INTO ticket_messages (ticket_id, author_type, author_name, message, created_at) VALUES (?,?,?,?,?)')
      .run(tid, 'customer', userName || 'Customer', description, t);
    audit('device', id, 'ticket_submit', '#' + tid + ' device key ' + (keySent ? 'verified' : 'not sent'), 'ok');
    notify('ticket.created', payloadFor(db.prepare('SELECT * FROM tickets WHERE id = ?').get(tid)));
    return { success: true, ticket_id: tid, ticket_number: tid };
  };

  deviceActions.getBranding = (i) => {
    if (!authDevice(i)) return { success: false, error: 'unauthorized' };
    const b = getSettings().branding;
    return { success: true, branding: { company_name: b.company_name, support_email: b.support_email, phone_number: b.phone_number, portal_slug: '' } };
  };

  deviceActions.getMyTickets = (i) => {
    const dev = authDevice(i);
    if (!dev) return { success: false, error: 'unauthorized' };
    const rows = db.prepare('SELECT * FROM tickets WHERE device_id = ? ORDER BY updated_at DESC LIMIT 200').all(dev.device_id);
    return { success: true, tickets: rows.map(outTicket) };
  };

  deviceActions.getCustomerConversation = (i) => {
    const dev = authDevice(i);
    if (!dev) return { success: false, error: 'unauthorized' };
    const t = ownTicket(i, dev);
    if (!t) return { success: false, error: 'ticket not found' };
    const rows = db.prepare('SELECT * FROM ticket_messages WHERE ticket_id = ? ORDER BY id').all(t.id);
    return { success: true, messages: rows.map(outMessage) };
  };

  deviceActions.getAttachments = (i) => {
    if (!authDevice(i)) return { success: false, error: 'unauthorized' };
    return { success: true, attachments: [] };
  };

  deviceActions.addCustomerReply = (i) => {
    const dev = authDevice(i);
    if (!dev) return { success: false, error: 'unauthorized' };
    const t = ownTicket(i, dev);
    if (!t) return { success: false, error: 'ticket not found' };
    const text = str(i.message, 5000);
    if (!text) return { success: false, error: 'message is empty' };
    const at = now();
    const reopened = t.status === 'resolved' || t.status === 'closed';
    db.prepare('INSERT INTO ticket_messages (ticket_id, author_type, author_name, message, created_at) VALUES (?,?,?,?,?)')
      .run(t.id, 'customer', t.user_name || 'Customer', text, at);
    db.prepare('UPDATE tickets SET updated_at = ?, status = ? WHERE id = ?').run(at, reopened ? 'open' : t.status, t.id);
    const fresh = db.prepare('SELECT * FROM tickets WHERE id = ?').get(t.id);
    notify('ticket.customer_reply', payloadFor(fresh, { author: t.user_name || 'Customer', text }));
    if (reopened) notify('ticket.status_changed', payloadFor(fresh));
    return { success: true, reopened };
  };

  deviceActions.customerUploadAttachment = () => ({ success: false, message: 'Attachments are not enabled on this server yet' });

  // Admin calls (served on /admin/api).
  adminActions.getTicketSettings = () => {
    const s = getSettings();
    const w = Object.assign({}, s.webhook, { has_secret: !!s.webhook.secret });
    delete w.secret;
    return { success: true, branding: s.branding, webhook: w, retention_days: s.retention_days, events: EVENTS, statuses: STATUSES };
  };

  adminActions.saveTicketSettings = (i) => {
    const cur = getSettings();
    const b = i.branding && typeof i.branding === 'object' ? i.branding : {};
    const w = i.webhook && typeof i.webhook === 'object' ? i.webhook : {};
    const url = w.url === undefined ? cur.webhook.url : str(w.url, 500);
    if (url && !/^https?:\/\//i.test(url)) return { success: false, error: 'webhook URL must start with http:// or https://' };
    const next = {
      branding: {
        company_name: str(b.company_name === undefined ? cur.branding.company_name : b.company_name, 100),
        support_email: str(b.support_email === undefined ? cur.branding.support_email : b.support_email, 200),
        phone_number: str(b.phone_number === undefined ? cur.branding.phone_number : b.phone_number, 50)
      },
      webhook: {
        enabled: w.enabled === undefined ? cur.webhook.enabled : isTrue(w.enabled),
        url,
        secret: isTrue(w.clear_secret) ? '' : (w.secret ? str(w.secret, 200) : cur.webhook.secret),
        format: w.format === 'slack' ? 'slack' : (w.format === 'json' ? 'json' : cur.webhook.format),
        events: Array.isArray(w.events) ? w.events.filter((e) => EVENTS.includes(e)) : cur.webhook.events
      },
      retention_days: i.retention_days === undefined ? cur.retention_days : Math.min(Math.max(Number(i.retention_days) || 0, 0), 3650)
    };
    putSettings(next);
    audit(i._user, '', 'save_ticket_settings', 'webhook ' + (next.webhook.enabled ? 'on' : 'off') + ', retention ' + next.retention_days, 'ok');
    return { success: true };
  };

  adminActions.testWebhook = async () => {
    const w = getSettings().webhook;
    if (!w.url) return { success: false, error: 'webhook URL is not set' };
    const sample = payloadFor({ id: 0, subject: 'Test ticket', description: 'This is a test from the dashboard', priority: 'medium', status: 'open', user_name: 'Test', user_email: '', device_id: 'test', device_name: 'Test device' });
    const r = await deliver(w, 'ticket.test', sample, 1);
    return r.ok ? { success: true, status: r.status } : { success: false, error: r.error };
  };

  adminActions.listTickets = (i) => {
    const where = [];
    const args = [];
    if (i.status) { where.push('status = ?'); args.push(String(i.status)); }
    if (i.device_id) { where.push('device_id = ?'); args.push(String(i.device_id)); }
    const per = Math.min(Number(i.per_page) || 100, 500);
    const rows = db.prepare('SELECT * FROM tickets ' + (where.length ? 'WHERE ' + where.join(' AND ') : '') + ' ORDER BY updated_at DESC LIMIT ?').all(...args, per);
    return { success: true, tickets: rows.map(adminTicket) };
  };

  adminActions.getTicket = (i) => {
    const t = db.prepare('SELECT * FROM tickets WHERE id = ?').get(Number(i.id));
    if (!t) return { success: false, code: 'not_found' };
    const rows = db.prepare('SELECT * FROM ticket_messages WHERE ticket_id = ? ORDER BY id').all(t.id);
    return { success: true, ticket: adminTicket(t), messages: rows.map(outMessage) };
  };

  adminActions.replyTicket = (i) => {
    const t = db.prepare('SELECT * FROM tickets WHERE id = ?').get(Number(i.id));
    if (!t) return { success: false, code: 'not_found' };
    const text = str(i.message, 5000);
    if (!text) return { success: false, error: 'message is empty' };
    const status = i.status ? String(i.status) : t.status;
    if (!STATUSES.includes(status)) return { success: false, error: 'unknown status' };
    const author = str(i._user, 100) || 'Support';
    const at = now();
    db.prepare('INSERT INTO ticket_messages (ticket_id, author_type, author_name, message, created_at) VALUES (?,?,?,?,?)').run(t.id, 'support', author, text, at);
    db.prepare('UPDATE tickets SET updated_at = ?, status = ? WHERE id = ?').run(at, status, t.id);
    const fresh = db.prepare('SELECT * FROM tickets WHERE id = ?').get(t.id);
    sendDevice(t.device_id, 'ticket:reply', { ticket_id: t.id });
    notify('ticket.staff_reply', payloadFor(fresh, { author, text }));
    if (status !== t.status) {
      sendDevice(t.device_id, 'ticket:status', { ticket_id: t.id, status });
      notify('ticket.status_changed', payloadFor(fresh));
    }
    audit(i._user, t.device_id, 'ticket_reply', '#' + t.id, 'ok');
    return { success: true };
  };

  adminActions.setTicketStatus = (i) => {
    const t = db.prepare('SELECT * FROM tickets WHERE id = ?').get(Number(i.id));
    if (!t) return { success: false, code: 'not_found' };
    const status = String(i.status || '');
    if (!STATUSES.includes(status)) return { success: false, error: 'unknown status' };
    db.prepare('UPDATE tickets SET status = ?, updated_at = ? WHERE id = ?').run(status, now(), t.id);
    if (status !== t.status) {
      sendDevice(t.device_id, 'ticket:status', { ticket_id: t.id, status });
      notify('ticket.status_changed', payloadFor(db.prepare('SELECT * FROM tickets WHERE id = ?').get(t.id)));
    }
    audit(i._user, t.device_id, 'ticket_status', '#' + t.id + ' ' + status, 'ok');
    return { success: true };
  };

  adminActions.deleteTicket = (i) => {
    const id = Number(i.id);
    db.prepare('DELETE FROM ticket_messages WHERE ticket_id = ?').run(id);
    db.prepare('DELETE FROM tickets WHERE id = ?').run(id);
    audit(i._user, '', 'ticket_delete', '#' + id, 'ok');
    return { success: true };
  };

  const purge = () => {
    const days = getSettings().retention_days;
    if (days <= 0) return;
    const cutoff = now() - days * 86400000;
    db.prepare('DELETE FROM ticket_messages WHERE ticket_id IN (SELECT id FROM tickets WHERE updated_at < ?)').run(cutoff);
    db.prepare('DELETE FROM tickets WHERE updated_at < ?').run(cutoff);
  };
  purge();
  setInterval(purge, 6 * 3600 * 1000).unref();
};
