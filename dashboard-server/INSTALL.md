# Installing the dashboard

Pick one: Windows, Linux or Docker. All three need the same things first.

1. A server that the HopToDesk devices can reach over HTTPS, with WebSockets allowed.
2. A hostname for it. Do not put the hostname in this repository.
3. A `SECRET_KEY` (64 hex characters). Keep a copy somewhere safe. Without it, stored device passwords and authenticator secrets cannot be read.

Generate the key once:

    node -e "console.log(require('crypto').randomBytes(32).toString('hex'))"

## HTTPS

The client requires `https://` and `wss://`, so the dashboard sits behind something that handles TLS. Either of these works:

- **Reverse proxy** (Caddy, nginx, IIS with ARR, and so on) on the same machine, forwarding to `127.0.0.1:3000`. Forward `/api`, `/admin` and `/socket.io/`, and allow WebSocket upgrades. Set `BIND=127.0.0.1` and `TRUST_PROXY=1`.
- **Cloudflare** (proxied record with WebSockets on, or a Cloudflare Tunnel). Set `TRUST_PROXY=1`.

A minimal Caddy site looks like this:

    dashboard.example.com {
        reverse_proxy 127.0.0.1:3000
    }

Caddy gets and renews the certificate itself and handles WebSockets without extra settings.

## Windows

1. Install Node.js 22.13 or newer (Node 24 LTS is the better choice) from nodejs.org.
2. Get the code and install the dependencies:

       git clone https://github.com/mjpcomp/hoptodesk-fork.git
       cd hoptodesk-fork\dashboard-server
       git checkout main-custom
       npm install

3. Create the settings:

       Copy-Item .env.example .env
       Copy-Item security.example.json security.json

   Edit `.env` (at least `SECRET_KEY`, `ADMIN_TOKEN` and `BOOTSTRAP_ADMINS`) and `security.json` (branding, and `webauthn.rp_id` once the hostname is known). The server does not load `.env` by itself. For a manual run, pass it in:

       node --env-file=.env server.js

4. Run it as a service so it starts at boot. NSSM is a simple option:

       nssm install DeviceDashboard "C:\Program Files\nodejs\node.exe" server.js
       nssm set DeviceDashboard AppDirectory "C:\path\to\hoptodesk-fork\dashboard-server"
       nssm set DeviceDashboard AppEnvironmentExtra SECRET_KEY=<key> ADMIN_TOKEN=<token> BOOTSTRAP_ADMINS=you@example.com TRUST_PROXY=1
       nssm start DeviceDashboard

   Keep the service account's access to the folder narrow: it needs write access to the database, `logs` and `audit-archive` only.
5. Open the firewall for the proxy only (443). Do not expose port 3000.

## Linux

1. Install Node.js 22.13 or newer and git.
2. Create a user and fetch the code:

       sudo useradd --system --home /opt/dashboard --shell /usr/sbin/nologin dashboard
       sudo git clone -b main-custom https://github.com/mjpcomp/hoptodesk-fork.git /opt/dashboard
       cd /opt/dashboard/dashboard-server
       sudo npm install --omit=dev
       sudo cp security.example.json security.json

3. Put the settings in an environment file that only root can read, `/etc/dashboard.env`:

       SECRET_KEY=<64 hex characters>
       ADMIN_TOKEN=<long random string>
       BOOTSTRAP_ADMINS=you@example.com
       BIND=127.0.0.1
       TRUST_PROXY=1
       DB_PATH=/var/lib/dashboard/dashboard.db

       sudo chmod 600 /etc/dashboard.env
       sudo mkdir -p /var/lib/dashboard && sudo chown dashboard: /var/lib/dashboard
       sudo chown -R dashboard: /opt/dashboard/dashboard-server/logs /opt/dashboard/dashboard-server/audit-archive 2>/dev/null || true

4. Create `/etc/systemd/system/dashboard.service`:

       [Unit]
       Description=Device dashboard
       After=network.target

       [Service]
       User=dashboard
       WorkingDirectory=/opt/dashboard/dashboard-server
       EnvironmentFile=/etc/dashboard.env
       ExecStart=/usr/bin/node server.js
       Restart=on-failure
       NoNewPrivileges=true
       ProtectSystem=full
       ReadWritePaths=/var/lib/dashboard /opt/dashboard/dashboard-server

       [Install]
       WantedBy=multi-user.target

       sudo systemctl daemon-reload
       sudo systemctl enable --now dashboard

   Logs also go to the journal (`journalctl -u dashboard`). If you rely on the journal's rotation, set `"logging": { "file": false }` in `security.json`.

## Docker

The image uses Node 22, runs as a non-root user, and keeps the database in the `/data` volume. Everything the server writes must live under `/data`, or it is lost when the container is rebuilt. The image's app folder is not writable.

1. Create `.env` from `.env.example` and set `SECRET_KEY`, `ADMIN_TOKEN`, `BOOTSTRAP_ADMINS` and `TRUST_PROXY=1`. Add:

       SECURITY_CONFIG=/data/security.json

2. Create `security.json` for the container, with these paths:

       {
         "logging": { "dir": "/data/logs" },
         "audit": { "archive_dir": "/data/audit-archive" }
       }

   Add your branding and webauthn sections too. Copy it into the volume after the first start, for example:

       docker compose up -d
       docker compose cp security.json dashboard:/data/security.json
       docker compose exec -u root dashboard chown node:node /data/security.json

3. The compose file publishes port 3000. Bind it to localhost when a proxy runs on the same host, by changing the port line to `'127.0.0.1:3000:3000'`.
4. Back up the `dashboard-data` volume.

## First sign-in

1. Start the server. The startup lines list the settings in force.
2. Open `/admin/` through the proxy and sign in. While no global admin has finished setup, the `ADMIN_TOKEN` works. Accounts listed in `BOOTSTRAP_ADMINS` start as global admins.
3. A global admin creates each admin from the Admins page, which gives a one-time setup link. The person opens it, chooses a password and enrolls an authenticator app or a passkey. Links last `SETUP_LINK_HOURS` (24 by default). After a global admin finishes setup, token sign-in is turned off unless `ALLOW_API_TOKENS=true`.
4. Add a passkey or security key as soon as you can, and keep backup codes somewhere safe.

## Recovery and checks

`localauth.js` has a command line for lockouts and lost devices. Run it from the `dashboard-server` folder, with the same environment as the server (`DB_PATH` and `SECRET_KEY`). In Docker, run it inside the container, for example `docker compose exec dashboard node localauth.js list`.

| Command | What it does |
| --- | --- |
| `node localauth.js list` | Lists the local sign-in accounts. |
| `node localauth.js unlock <username>` | Clears a lockout for one account. `--all` clears every account. |
| `node localauth.js reset <username>` | Starts the account over. It removes the password, authenticator, backup codes and passkeys, ends the account's sessions, and prints a new setup link. |
| `node localauth.js passkeys-clear <username> [host]` | Removes the account's passkeys, optionally only those for one hostname. Use it after the dashboard moves to a new hostname. |
| `node localauth.js check-config` | Checks `security.json`. |

Keep at least one global admin whose sign-in works. If every global admin is locked out, `unlock` or `reset` from the server console is the way back in.

## New devices and invite codes

New devices wait for approval in a hidden group before they appear for most admins. Invite codes, reviewers, bulk actions and removal are described in `ENROLLMENT.md`. For a planned rollout, create a code that skips quarantine on the New devices page. It needs an expiry time, a device limit, or both.

## The Terminal button

The Terminal button opens a link of the form `htdterm://<device id>`. Each technician PC needs a one-time registration that makes that link run `hoptodesk.exe --terminal`. Run this once on each PC. It asks for administrator approval if it isn't already elevated, or deploy it as a SYSTEM script through Action1:

    powershell -ExecutionPolicy Bypass -File tools\install-terminal-link.ps1

Use `-Remove` to undo it. The device must also have Remote Terminal switched on in HopToDesk, or through the `terminal` policy setting.

## Backups

Back up three things: the database, `security.json`, and `SECRET_KEY`. Copy `audit-archive` somewhere the server cannot write if you need an audit record that cannot be altered.

## Updating

    git pull
    npm install --omit=dev
    # restart the service (or: docker compose up -d --build)

The sidebar shows the running version after the restart.
