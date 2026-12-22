(function () {
  const b2u = (buf) => {
    let s = '';
    for (const x of new Uint8Array(buf)) s += String.fromCharCode(x);
    return btoa(s).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
  };
  const u2b = (str) => {
    let s = str.replace(/-/g, '+').replace(/_/g, '/');
    while (s.length % 4) s += '=';
    const bin = atob(s);
    const a = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) a[i] = bin.charCodeAt(i);
    return a.buffer;
  };
  const supported = () => !!(window.PublicKeyCredential && navigator.credentials && window.isSecureContext);

  async function create(opts) {
    const pk = Object.assign({}, opts, {
      challenge: u2b(opts.challenge),
      user: Object.assign({}, opts.user, { id: u2b(opts.user.id) }),
      excludeCredentials: (opts.excludeCredentials || []).map((c) => Object.assign({}, c, { id: u2b(c.id) }))
    });
    const cred = await navigator.credentials.create({ publicKey: pk });
    const r = cred.response;
    return {
      id: cred.id, rawId: b2u(cred.rawId), type: cred.type, authenticatorAttachment: cred.authenticatorAttachment || undefined,
      clientExtensionResults: cred.getClientExtensionResults(),
      response: { clientDataJSON: b2u(r.clientDataJSON), attestationObject: b2u(r.attestationObject), transports: r.getTransports ? r.getTransports() : [] }
    };
  }

  async function get(opts) {
    const pk = Object.assign({}, opts, {
      challenge: u2b(opts.challenge),
      allowCredentials: (opts.allowCredentials || []).map((c) => Object.assign({}, c, { id: u2b(c.id) }))
    });
    const cred = await navigator.credentials.get({ publicKey: pk });
    const r = cred.response;
    return {
      id: cred.id, rawId: b2u(cred.rawId), type: cred.type, authenticatorAttachment: cred.authenticatorAttachment || undefined,
      clientExtensionResults: cred.getClientExtensionResults(),
      response: {
        clientDataJSON: b2u(r.clientDataJSON), authenticatorData: b2u(r.authenticatorData), signature: b2u(r.signature),
        userHandle: r.userHandle ? b2u(r.userHandle) : undefined
      }
    };
  }

  window.HTDWebAuthn = { supported, create, get };
})();
