# Device dashboard

A self-hosted dashboard for managing HopToDesk devices: see which machines are online, open remote sessions, transfer files, open a terminal, run Backstage checks, manage passwords and policies, and keep an audit trail. It speaks the dashboard protocol that the HopToDesk client uses (see `../docs/PROTOCOL.md`).

Tested with the HopToDesk client on Windows. Parts of the protocol are still not implemented, listed at the end.

## What it does

- **Devices:** online status, health readings, hardware details, notes, tags and a per-device view of session history.
- **Remote access:** Connect and Files buttons that open the HopToDesk client, with the stored device password when the admin is allowed to use it. A Terminal button opens a command line through a small link handler installed on each technician PC (see `INSTALL.md`).
- **Backstage:** processes, installed apps, services (including start and stop) and event logs, without starting a remote session.
- **Groups and policy:** a device can belong to several groups. A global policy, group policies and per-device overrides are pushed to the clients.
- **Passwords:** set one password on many devices, store device passwords encrypted, and reveal them only to admins who hold that permission.
- **Admins and roles:** named admins with roles and group-limited scope.
- **Sign-in:** username and password, then an authenticator code or a passkey or security key, with backup codes.
- **Audit and logging:** an audit trail of admin actions, a rotating server log, retention with archives, and a guard that blocks risky actions if storage for the audit log runs out. See `AUDIT-AND-LOGGING.md`.
- **Tickets:** support tickets raised from the client, with replies and an optional webhook.
- **Versioning:** a date-serial version shown in the sidebar, with a notice when a newer version is on GitHub.

## Requirements

- Node.js 22.13 or newer. The server uses the built-in `node:sqlite` module, which needs no flag from 22.13. Node 24 LTS is the better choice for a new install.
- A way to serve HTTPS. The client requires `https://` and `wss://`, so put the server behind a reverse proxy or Cloudflare. See `INSTALL.md`.
- The official HopToDesk client on each device.

## Quick start

    cd dashboard-server
    npm install
    cp .env.example .env     # edit it: SECRET_KEY, ADMIN_TOKEN, BOOTSTRAP_ADMINS
    node --env-file=.env server.js

The server reads real environment variables and does not load `.env` by itself, so `--env-file` (Node 20.6 and newer) is needed for a manual run. A service or container sets them another way, see `INSTALL.md`. The dashboard is served at `/admin/`.

## Configuration

Two places hold settings.

### Environment variables

| Variable | Default | Purpose |
| --- | --- | --- |
| `PORT`, `BIND` | `3000`, `0.0.0.0` | Where the server listens. Use `BIND=127.0.0.1` behind a proxy on the same machine. |
| `DB_PATH` | `./dashboard.db` | SQLite database file. |
| `SECRET_KEY` | none | Required. 64 hex characters. Encrypts stored device passwords and authenticator secrets. Back it up: losing it makes stored passwords unreadable. Generate with `node -e "console.log(require('crypto').randomBytes(32).toString('hex'))"`. |
| `AUTH_MODE` | `token` | `token`, `proxy`, `cf-access` or `none`. How the first layer of admin authentication works. |
| `ADMIN_TOKEN` | none | Shared bearer token, used in `token` mode. It is locked out once a global admin has finished sign-in setup, unless `ALLOW_API_TOKENS=true`. |
| `BOOTSTRAP_ADMINS` | none | Comma-separated sign-in identities that start as global admins. |
| `AUTH_REQUIRE_MFA` | `true` | Set to `false` only for testing. |
| `ALLOW_API_TOKENS` | `false` | Keep tokens working after MFA is set up. |
| `TRUST_PROXY` | none | Number of reverse proxies in front of the server (`1` for one). Needed for correct client addresses and secure cookies. |
| `COOKIE_SECURE`, `PUBLIC_HOST` | auto, none | Cookie and origin handling behind a proxy. |
| `SETUP_LINK_HOURS` | `24` | How long a sign-in setup link lasts. |
| `TOTP_ISSUER` | `Device Dashboard` | Name shown in authenticator apps. |
| `SECURITY_CONFIG` | `./security.json` | Path to the security settings file. |
| `ACCOUNT_ID`, `ACCOUNT_NAME`, `MAX_DEVICES` | `acct-1`, `My Organization`, `0` | Account details sent to devices and an optional device cap. `ACCOUNT_ID` must not start with `DASH-`. |
| `SIGNAL_*`, `TURN_*` | none | Private network settings pushed to devices at enrollment. |
| `ENABLE_RUN_COMMAND`, `ENABLE_RAW_MCP` | off | Risky features, off unless set to `true`. |
| `UPDATE_CHECK` | on | Set to `off` to stop the check for a newer version on GitHub. |

`.env.example` lists these with comments.

### `security.json`

Copy `security.example.json` to `security.json` and edit it. The file is ignored by git, is never writable through the dashboard, and is re-read while the server runs. Sections:

- `lockout`, `limits`, `session`: sign-in lockout, rate limits and session lengths.
- `branding`: product name, tagline, contact addresses and legal text shown on the sign-in page.
- `webauthn`: passkey settings. Leave `rp_id` empty for local testing, and set it to the dashboard hostname for a real deployment. `require_device_bound` limits sign-in to hardware security keys.
- `audit` and `logging`: retention, storage limits and log rotation. See `AUDIT-AND-LOGGING.md`.
- `trusted_ips`: addresses exempt from the per-address rate limit.

Do not commit `security.json`, `.env`, the database, or anything under `logs/` or `audit-archive/`.

## Pointing a client at it

Add these entries to the client `api.json`, alongside `rendezvous` and `turnservers`:

    dashboardapi: host = <your dashboard hostname>, port = 443
    dashboardws:  host = <your dashboard hostname>, port = 443

Then enter an invite code in the client under Settings > Dashboard. Create invite codes from the Devices page.

## New devices and invite codes

New devices, and existing devices that enroll again, go to a "New devices" group first. Only global admins and the reviewers named on the New devices page (Settings tab) can see that group. A reviewer can connect, browse files and open a terminal to find out whose machine it is, then approve it into a real group. Sending passwords, network or policy changes and Backstage changes to a waiting device is blocked until it is approved. A device that enrolls again also loses its stored password, and its earlier groups are offered when it is approved.

Invite codes are managed on the same page: a label, an expiry time, a limit on how many devices may use it, and a Revoke button. Revoking can also send every device that enrolled with that code back to quarantine. A code made for a planned rollout can skip quarantine and put devices straight into a group, but it must have an expiry time, a use limit, or both. Set `ALLOW_PERMANENT_SKIP_CODES=true` on the server to allow codes with neither. A webhook can announce new devices, devices that enrolled again, and revoked codes.

## Updating

    git pull
    npm install
    # restart the server

Each change bumps `version.json`. The sidebar shows the running version. The server reads it at start, so a restart is needed before the new number appears.

## Not implemented yet

Easy access and SSO for devices, desk links, session recordings, and multi-tenant accounts.
