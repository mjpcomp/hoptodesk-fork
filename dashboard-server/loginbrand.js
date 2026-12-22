'use strict';
// Public branding for the sign-in page and legal pages. Values come from the "branding" section of security.json
// plus the logo already saved on the dashboard. Nothing secret is returned.
module.exports = function install({ db, route, cfg, parseJson, ipOk }) {
  route('branding', () => {
    const c = cfg();
    const b = c.branding;
    let logo = '';
    try {
      const r = db.prepare("SELECT value FROM settings WHERE key = 'logo'").get();
      const j = r ? parseJson(r.value) : null;
      if (j && typeof j.data_url === 'string' && j.data_url.startsWith('data:image/')) logo = j.data_url;
    } catch (e) { /* no logo saved yet */ }
    return {
      body: {
        branding: {
          product_name: b.product_name, tagline: b.tagline, points: b.points, company_name: b.company_name,
          emails_set: ['contact_email', 'privacy_email', 'security_email'].filter((k) => b[k]),
          legal_effective_date: b.legal_effective_date, retention: b.retention, network_provider: b.network_provider,
          show_legal: b.show_legal, logo_style: b.logo_style, logo_height: b.logo_height, session_max_hours: c.session.max_hours, logo
        }
      }
    };
  });

  // Email addresses are only handed out when someone clicks "Show email address" on a legal page.
  route('branding/contact', (req) => {
    if (ipOk && !ipOk(req, 'brandip:')) return { status: 429, body: { success: false, error: 'Too many requests. Try again later.' } };
    const b = cfg().branding;
    return { body: { contact: { contact_email: b.contact_email, privacy_email: b.privacy_email, security_email: b.security_email } } };
  });
};
