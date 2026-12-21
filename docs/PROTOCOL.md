# HopToDesk device <-> dashboard protocol (derived from client source)

Source: src/dashboard.rs, src/device_link.rs, src/dashboard_devices.rs (client 1.46.x). Verified against a live client (1.46.99) for: validateInvite, registerDevice, getNetworkSettingsByInvite, the Socket.IO handshake, register, heartbeat, local_activity and settings:device_name. Everything else is read from code only.

## Endpoints

The client derives both from one host: `https://HOST/api` and `wss://HOST/socket.io/`. Defaults are dashboard.hoptodesk.com. Overrides: options dashboard-api-url / dashboard-ws-url, the device-settings.toml link file, a dashboard_region object in a REST reply, or dashboardapi / dashboardws entries (host, port) in api.json.

Caveat: only the async validate_invite path refreshes the endpoints from api.json. The blocking invite check (fetch_invite, check_invite_code, invite_account_name) uses whatever dashboard-api-url is already set, so on a fresh install it can query dashboard.hoptodesk.com first. Workaround: set dashboard-api-url, dashboard-ws-url and dashboard-region-pinned=Y under [options] in HopToDesk2.toml, or patch fetch_invite to call refresh_dashboard_endpoints first.

## REST: POST/GET /api?action=NAME

- validateInvite (GET, invite_code): reply success=true and invite{enrollment_token, dashboard_user_id, invite_type, account_name}. dashboard_user_id must not start with DASH-. Failure: success=false plus message or error.
- registerDevice (POST form): device_id, device_name, computer_name, os, mac_address, key_capable, optional enrollment_token, invite_code, device_key, build_id. Reply success=true, device_key, dashboard_user_id, account_name; optional deployment_settings{enable_unattended_access, default_password, enable_auto_record, enable_easy_access, tamper_code} and network. Failure: success=false, error, and code=device_limit for the device cap.
- getNetworkSettingsByInvite (GET, invite_code, device_id, device_key): reply success=true, network_type=custom, then api_json object or flat fields turn_host, turn_port, turn_username, turn_password, turn_protocol, rendezvous_host, rendezvous_port, rendezvousssl_host, rendezvousssl_port, signal_token. success=false is accepted and ignored.
- Authenticated device calls (JSON body with device_id, dashboard_user_id, device_key): deskLinkToken, deskLinkVerify, deskLinkEnded, deviceSessionRights. Error codes device_key_invalid / device_key_required make the client unlink and re-register.
- Support portal calls (not implemented in the scaffold): submitTicket, getMyTickets, getCustomerConversation, getAttachments, addCustomerReply, customerUploadAttachment, uploadSupportLogs, getBranding, avatarMintToken, checkEasyAccess, verifyEasyAccess, getShareInvite.

## Socket.IO (Engine.IO v4, websocket transport only)

URL: wss://HOST/socket.io/?dashboard_user_id=ID&EIO=4&transport=websocket. Namespace /device (client sends 40/device, and expects 40/device). Server ping 2, client pong 3. Client reconnects after 240 s silence. Events are framed as 42/device,[name,payload].

### Device -> server

register, heartbeat (every 120 s, first one immediately), device:set_name, remote_session_start, remote_session_end, local_activity {device_id, active}, host_restarting, site_off, app_restarted, session:note, tamper_attempt, log_token:request, mcp:response, settings:password_result.

remote_session_start / remote_session_end payload: device_id, session_type (default screen), remote_ip, timestamp (unix seconds); start adds issue and peer_name when set; end adds reason when set.

register payload: device_id, dashboard_user_id, key_capable, key_scheme, device_key, timezone, requested_name, computer_name, os, mac_address, local_ip, local_ip_config, wol_enabled, two_fa, desk_capable, session_rights_capable, set_password, system{os_version, user, domain, mem_total_mb, hardware}, optional user_company, user_computer.

heartbeat payload: device_id, timezone, in_session, wol_enabled, cpu_pct, mem_pct, disk_pct, disk_free_mb, disks[{mount, total_mb, free_mb, system}], battery_pct, on_ac, uptime_secs, boot_time, temps{cpu, gpu, disk}, version, build_id, app_name, and system only when changed.

Hardware inventory and temperatures are sent only when the client option enable-sensor-reads is on and the sensor_reads policy is not false. A dashboard can deny it but cannot turn it on.

### Server -> device

registered (dashboard_user_id, device_id, device_key, optional account_access_only, easy_access, device_policy, desk, device_name, session_notes), heartbeat_ack, recording:ack, app_restarted_ack, host_restarting_ack, error{code}, unlinked, settings:access_lock{locked}, settings:easy_access{enabled}, settings:password{change_id, password}, settings:desk{desk}, settings:session_notes{enabled}, settings:device_name{name}, settings:device_policy{...}, settings:network{...}, ticket:reply, ticket:status, wol:send{target_mac}, log_token{token}, mcp:request{request_id, actor, payload}.

### settings:device_policy payload

The payload is the full desired state. Missing keys release the restriction.

- Booleans where false denies the feature: file_transfer, clipboard, keyboard, audio, remote_printing, terminal, tunnel, kvm, sensor_reads, usb_devices.
- Booleans where true forces a setting: recording, require_approval (ignored when approval_countdown > 0), direct_connections, remote_printing_on (needs remote_printing not false), skip_approval_file_transfer, skip_approval_terminal, settings_admin_only, keep_screen_on, lock_after_session.
- Integers: approval_countdown (seconds, 0 to 300), recording_retention_days, session_timeout.
- session_rights_strictest: object, shape not yet confirmed.

### settings:network payload

{network_type, api_json}. network_type custom with an api_json object writes a managed api.json (rendezvous or rendezvousssl, turnservers, and so on) and reloads the network. Any other network_type removes the managed file and returns to the HopToDesk network. Custom without an api_json object is ignored.

## Open questions

- Shape of session_rights_strictest.
- Whether the client requires signal_token for a private signal server.
- Contents of the deployment_settings and network objects in the registerDevice reply beyond the keys listed above.
