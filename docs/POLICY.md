# Policies and stored passwords

## Layers

The effective policy of a device is built from three layers, lowest first:

1. Global policy (Policy tab, or setGlobalPolicy).
2. The policy of the group the device belongs to (saveGroup, setDeviceGroup). A device is in one group at most.
3. A per-device override (setPolicy with a device_id; an empty policy clears it).

A later layer replaces a setting from an earlier one, unless the setting is locked by the global policy. The global policy locks settings in two ways: a list of locked keys, and the switch allow_group_override=false, which locks every setting the global policy itself defines. A setting that is not set in a layer is inherited.

The server stores the computed policy on the device row and pushes it (settings:device_policy) to every socket of the device whenever the global policy, a group, a membership or an override changes, and again when the device registers. The client treats missing keys as released, so each push is the full desired state.

## Setting values

- Deny settings (file_transfer, clipboard, keyboard, audio, remote_printing, terminal, tunnel, kvm, sensor_reads, usb_devices): false blocks, true allows.
- Force settings (recording, require_approval, direct_connections, remote_printing_on, skip_approval_file_transfer, skip_approval_terminal, settings_admin_only, keep_screen_on, lock_after_session): true forces the setting on.
- Numbers: approval_countdown (0 to 300 seconds), recording_retention_days, session_timeout.

## Connection passwords

- setPassword pushes a new connection password to the device (settings:password) and, unless save=false, stores it. Passwords are 6 to 64 characters of letters, digits and _ . ~ - so they can travel inside a connect link. Leave the password empty or send generate=true to get a random one back once.
- savePassword stores the password a device already has, without changing the device.
- clearPassword forgets it.
- Storage is AES-256-GCM with SECRET_KEY, 64 hex characters. Generate one with: node -e "console.log(require('crypto').randomBytes(32).toString('hex'))". Without SECRET_KEY nothing is stored. Keep the key outside the database and back it up, because stored passwords cannot be read without it.
- getConnectionLink returns hoptodesk://connect/ID/PASSWORD when a link-safe password is stored, and records the request in the audit table. File transfer links never carry the password.

A connect link with a password in it is visible to the administrator's browser and to the local HopToDesk client. Only give the admin API to people allowed to connect to those devices.
