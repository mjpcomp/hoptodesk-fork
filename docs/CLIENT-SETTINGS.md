# Client settings

The HopToDesk client can import a settings file. The same mechanism is exposed to the dashboard as the device's import and export settings MCP tools, so the server can change a device's settings without touching its files.

## Actions (admin API)

- getClientSettingsSchema: lists the settings that can be changed.
- getClientSettings: device_id. Returns the current values from the device (the export settings tool).
- setClientSettings: settings object, and either device_id or device_ids (up to 200). Returns the result per device: applied and skipped keys. Offline devices fail with code offline.

Example: let a device accept a permanent password again.

    POST /admin/api?action=setClientSettings
    { "device_id": "137695354", "settings": { "verification-method": "both" } }

verification-method takes use-temporary-password, use-permanent-password, use-both-passwords or both. The value both clears the option to the client default, which allows both kinds of password.

## What can be changed

Switches (true or false): enable-keyboard, allow-local-mouse-priority, enable-clipboard, enable-file-transfer, enable-remote-restart, enable-tunnel, enable-terminal, enable-usb-devices, enable-audio, direct-server, relay-443-only, allow-direct-connections, allow-sni, enable-lan-discovery, allow-remote-config-modification, unattended-access, allow-auto-record-incoming, allow-new-otp-after-session, allow-lock-after-session.

Choices: approve-mode (password or click) and verification-method. Also recording-retention-days (0 to 3650) and whitelist (a list of IP addresses or CIDR ranges, needs confirm=true because a wrong list can lock everyone out).

## What cannot

Identity, keys, passwords, server and network addresses, and the dashboard link itself are not allowed in a settings file. Settings that a dashboard policy sets, or that the app build locks, are skipped by the client and reported in skipped.

## Loading order

clientsettings.js has to be loaded after extensions.js and before backstage.js in server.js. Until a permission is added to admins.js, only global admins can call these actions.
