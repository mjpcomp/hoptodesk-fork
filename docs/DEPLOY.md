# Deploying dashboard-server

## Paths and who may reach them

- Public, for devices: /api (device actions), /socket.io (device websocket), /healthz.
- Protected, for admins: /admin (static UI) and /admin/api (admin API).

Whatever protects the server (Cloudflare Access, a VPN, a reverse proxy login, a firewall rule) should cover /admin and /admin/api only. Devices cannot pass a login page, so never put /api or /socket.io behind one.

## Admin authentication (AUTH_MODE)

- token: send Authorization: Bearer ADMIN_TOKEN. Default.
- proxy: the reverse proxy authenticates users and sets a header (AUTH_PROXY_HEADER, default x-forwarded-user) plus a shared secret header (AUTH_PROXY_SECRET_HEADER with AUTH_PROXY_SECRET). Restrict users with AUTH_ALLOWED_USERS.
- cf-access: the server verifies the Cf-Access-Jwt-Assertion token against your team keys. Set CF_ACCESS_TEAM (the part before .cloudflareaccess.com) and CF_ACCESS_AUD (the application audience tag). AUTH_ALLOW_TOKEN=true additionally accepts the bearer token for scripts.
- none: no admin authentication. Use only when the network already restricts access, for example a private VPN.

## Cloudflare Tunnel plus Access

1. Create a named tunnel and route your hostname to http://localhost:3000.
2. In Zero Trust, add a self-hosted application for hostname/admin* with an allow policy for your admins.
3. Do not add an Access policy to /api or /socket.io.
4. Set AUTH_MODE=cf-access with CF_ACCESS_TEAM and CF_ACCESS_AUD.

## Docker

    cd dashboard-server
    cp .env.example .env     # edit values
    docker compose up -d --build

Data lives in the dashboard-data volume (SQLite at /data/dashboard.db). Back that up. Behind a reverse proxy set TRUST_PROXY=1, and make sure the proxy forwards websocket upgrades for /socket.io.

## Admin API examples

All calls are POST or GET to /admin/api?action=NAME with JSON bodies.

- getDevices, getDeviceDetails (device_id), createInvite, setDeviceName, setPassword, wakeDevice, deleteDevice
- setPolicy (device_id or all=true, policy object), setNetwork (dry run unless confirm=true)
- backstage: device_id, operation, optional limit, lines, days, sort_by, host, log, level, process_name, pid. Write operations (restart_hoptodesk, kill_process, flush_dns, reboot_device, shutdown_device, clear_temp_files, run_update_check, update_client, restart_service) need confirm=true.
- runCommand: needs ENABLE_RUN_COMMAND=true and confirm=true.
- mcp: tools/list and ping only, unless ENABLE_RAW_MCP=true.
- getSessions, getAudit, getSockets

Every mcp, backstage and runCommand call is recorded in the audit table with the authenticated user.
