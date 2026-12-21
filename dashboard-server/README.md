# dashboard-server

Self-hosted dashboard backend for the HopToDesk client. Implements the device protocol described in ../docs/PROTOCOL.md. Status: scaffold written from reading the client source; not yet tested against a live client.

## Run

    cd dashboard-server
    npm install
    ADMIN_TOKEN=change-me node server.js

Environment: PORT (3000), ADMIN_TOKEN (required), DB_PATH, ACCOUNT_ID (acct-1, must not start with DASH-), ACCOUNT_NAME, MAX_DEVICES (0 = unlimited), SIGNAL_HOST / SIGNAL_PORT, SIGNAL_SSL_HOST / SIGNAL_SSL_PORT, TURN_HOST / TURN_PORT / TURN_USERNAME / TURN_PASSWORD / TURN_PROTOCOL, DEBUG_EVENTS=1 to log every event name.

## TLS

The client requires https:// and wss://. Put the server behind Cloudflare (proxied, WebSockets on) or any reverse proxy that terminates TLS and forwards /api and /socket.io/.

## Pointing a client at it

Add these entries to the client api.json (alongside rendezvous and turnservers):

    dashboardapi: host = dash.example.com, port = 443
    dashboardws:  host = dash.example.com, port = 443

Then enter an invite code in Settings > Dashboard. Create invite codes at /admin or with POST /api?action=createInvite and the admin Bearer token.

## Admin API (Bearer ADMIN_TOKEN)

createInvite, getDevices, getDeviceDetails, setDeviceName, setPolicy, setPassword, wakeDevice, mcp, deleteDevice.

## Not implemented yet

Support tickets and attachments, branding, easy access and SSO, desk links, session history and recordings, multi-tenant accounts, device policy key validation.
