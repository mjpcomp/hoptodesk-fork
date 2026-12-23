# New devices, invite codes and bulk actions

This covers how devices enroll, how the quarantine works, how invite codes are managed, and how devices are removed or changed in bulk. Everything here is under **New devices** in the sidebar and the **Devices** page.

## How enrollment works

A device enrolls by entering an invite code in the HopToDesk client. What happens next depends on the code and on whether the server already knows the device.

| Situation | Result |
| --- | --- |
| New device ID, normal code | Goes to quarantine. |
| New device ID, code that skips quarantine | Goes straight to the code's group, or to no group. |
| Known device, still holding its saved key | Treated as the same device. Nothing changes. |
| Known device registering with a code but without a key the server accepts (for example after a reinstall that wiped its settings) | Goes back to quarantine. Its stored password is cleared and its groups are saved. |
| A device you removed, enrolling again | Treated as a new device and goes to quarantine. |

Turning quarantine off in Settings makes normal codes behave like skip codes without a group. Devices already waiting stay hidden until they are approved.

## Quarantine

The quarantine is a group called **New devices**. It is hidden from everyone except global admins and the reviewers named in Settings. For everyone else the devices do not appear in the device list, group lists, counts, audit log, tickets or sessions.

Blocked on a waiting device, for everyone: setting or changing passwords, network settings, client settings, per-device policy overrides, running commands, raw MCP, Backstage changes, and the bulk Backstage and wake actions. Connect, Files, Terminal and read-only Backstage follow the reviewer's role, so you can look around to find out whose machine it is.

The group cannot be picked in the normal **Add to group** menus, and its "x" pill cannot be removed from the Devices page. The only ways in are enrollment and **Send to quarantine**. The only way out is **Approve**. The group cannot be deleted while quarantine is on or devices are waiting in it. It can be renamed on the Policy page.

## Reviewers and permissions

Global admins can always review. Name other admins in **Settings > Reviewers**. A reviewer still needs the permissions of their role:

- `devices.view` to open the page and see waiting devices.
- `policy.assign` to approve devices or send them to quarantine. A reviewer can only approve into groups in their own scope.
- `remote.connect` and `remote.files` to connect or browse files on a waiting device.

When an admin's role, scope or reviewer status changes, their open pages show a blue bar within about 20 seconds that reads "Your access was changed". Clicking it reloads the page.

## Approving devices

On the **Waiting for approval** tab, tick the devices and choose where they go. The **Approve** button stays disabled until you choose.

- **Their previous groups:** puts each device back into the groups it had before quarantine. Devices with no saved groups end up without a group.
- **A group:** puts all ticked devices into that group.
- **No group.**

Each approval shows a confirmation that lists every device and its destination. It warns you when devices had groups that will not be restored, or have none saved.

The **Select...** menu ticks devices in bulk. Selections add up, and "Clear the selection" resets them:

- all devices, or devices with saved groups, or devices with none;
- devices from one invite code;
- devices that had a particular group, and devices that had exactly one combination of groups (for example only Group A, or Group A and Group B).

Each row shows why the device is waiting (new device, registered again, its code was revoked, or sent by someone) and its saved groups.

## Sending devices to quarantine

Tick devices on the Devices page, open **Actions for selected** and choose **Send to quarantine**. This is for global admins and reviewers with `policy.assign`. The devices' groups are saved so they can be restored with the approval screen, and the action is audited.

## Invite codes

Manage codes on **New devices > Invite codes**. Each code has a label, an optional expiry time in hours, and an optional limit on how many devices may use it. The **Devices** button on a code lists the devices that enrolled with it, with their groups and status.

**Codes that skip quarantine** are for planned rollouts, for example pushing the client to 50 machines with a software deployment tool. They need a label, and an expiry time, a device limit, or both. The longest expiry is 90 days. A code made for 50 devices over 24 hours stops working when either runs out. Set `ALLOW_PERMANENT_SKIP_CODES=true` in the server environment to allow codes with neither. It is deliberately not a setting in the web page. Use it only where nobody can take over a device, such as a closed network.

Every registration with a code counts as one use, including the same machine enrolling again. A revoked, expired or used-up code is refused with a message, and the attempt is audited as `enroll_refused`.

**Revoking.** *Revoke* stops new enrollments. Devices that already enrolled keep working. *Revoke and quarantine N* also sends every device that enrolled with the code back to quarantine. The confirmation lists the devices that will move, with their groups. After revoking, the same button reads *Quarantine its N devices*. Restore them with **Restore** from the Waiting tab.

`MAX_DEVICES` still sets an overall cap on enrolled devices.

## Settings

- **Quarantine on or off.**
- **Reviewers.** The list starts empty.
- **Webhook.** Optional. Choose JSON or a short text message, an optional signing secret (HMAC-SHA256, sent as `sha256=...` in the `X-Signature` header), and which events to announce: `device.quarantined`, `device.reenrolled`, `device.enrolled` and `invite.revoked`. Delivery is tried three times. A test message uses the saved settings.

## Removing devices

A device is removed with **Remove this device** at the bottom of its expanded panel, or with **Actions for selected > Remove from dashboard** for several. This needs `devices.delete` and respects group scope. You must type the device ID (one device) or the number of devices (several) to confirm, and the server checks it again. It also asks for the step-up verification (passkey or authenticator code) when the session has not had one recently.

Removal deletes the device's stored password, groups, policy overrides, enrollment record and notes. Session history, tickets and the audit log are kept. An online device is told to unlink. An offline device is not told, and must be unlinked on the machine. Up to 200 devices can be removed at once.

## Bulk actions on selected devices

Tick devices on the Devices page and use **Actions for selected**. Only actions your role allows appear.

| Action | Permission | Notes |
| --- | --- | --- |
| Restart HopToDesk, flush DNS, clear temporary files, check for updates | `backstage.write` | Confirmation. |
| Update HopToDesk, reboot, shut down | `backstage.write` | Type the number of devices to confirm. |
| Wake | `devices.wake` | Confirmation. |
| Remove from dashboard | `devices.delete` | Type the number of devices to confirm. |
| Send to quarantine | `policy.assign` and reviewer | Confirmation. |

Offline devices are skipped and reported. Backstage and wake actions take up to 100 devices at a time. Every device gets its own audit row, plus one summary row (`bulk_backstage`, `bulk_wake` or `bulk_remove`). Devices outside the admin's scope, and devices in quarantine, are refused.

## What limited admins see

An admin limited to some groups sees only those groups' names, wherever a device's groups are listed: device rows, search, the expanded panel, and the effective policy view. They can see that a policy setting applies to a device and cannot change it, without learning which group outside their scope supplies it. The sidebar shows the count of devices they can see, with the online number on hover. The **New devices** link shows a count of devices waiting for reviewers.

## Audit events

`device_quarantined`, `device_approved`, `device_enrolled`, `device_removed`, `enroll_refused`, `create_invite`, `revoke_invite`, `save_enrollment_settings`, `enrollment_webhook`, `bulk_remove`, `bulk_backstage`, `bulk_wake`.
