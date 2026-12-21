# Admins, roles and scopes

## Sign-in

Every admin ends up with a unique display name. That name appears in the audit log, in ticket replies and in webhook payloads.

- Personal token: the global admin creates one per person in Admins. It is shown once and stored only as a SHA-256 hash. Send it as a Bearer token.
- Cloudflare Access or proxy sign-in: set the admin's sign-in email. A person who passes the gateway but has no admin record is refused.
- Shared token: ADMIN_TOKEN signs in as one global admin whose display name is set in Settings (Support by default). Switch it off once named admins work. This needs at least one active global admin.
- BOOTSTRAP_ADMINS: comma separated emails that are created as global admins at startup. Use it with proxy or cf-access modes so you cannot lock yourself out.

## Roles and permissions

A role is a set of permissions. Global admin has everything and cannot be edited. Technician, Helpdesk and Read-only are presets you can edit, and you can add custom roles. Permissions cover devices, remote access, stored passwords, Backstage (read, write, commands, raw), policy and network, tickets, the audit log and admin management.

The stored connection password only goes into a connect link for admins with remote.saved_password. Others get a link that makes the client ask for the password.

## Scope

An admin is either unrestricted or limited to groups (and optionally ungrouped devices). A limited admin sees only those devices, and only their tickets and audit entries, and cannot act on other devices even by ID. Actions that affect everything need an unrestricted admin: creating invites, the global policy, creating or deleting groups, ticket branding and webhook settings, network changes for all devices, and managing admins.

## Safety

- Every admin action is wrapped. An action without a rule is limited to global admins, so a new feature does not become open by accident. admins.js must be loaded last in server.js.
- The signed-in name is set by the server and cannot be supplied in a request.
- The last active global admin cannot be deleted, deactivated or demoted.
- Denied attempts are written to the audit log.
- Only give admins.manage to people you trust fully. It lets them create admins with any role.
