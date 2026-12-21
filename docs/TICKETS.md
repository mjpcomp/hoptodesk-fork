# Support tickets

The ticket window in the HopToDesk app talks to the dashboard the device is linked to. This server implements the calls it makes: submitTicket, getBranding, getMyTickets, getCustomerConversation, getAttachments, addCustomerReply and customerUploadAttachment. They are served on /api and, except for submitTicket, require the device key.

## Delivery

Tickets and messages are always stored in the server database, because the client lists them under My Tickets and shows replies from there. On top of that you can switch on a webhook in Tickets, Settings:

- Events: ticket.created, ticket.customer_reply, ticket.staff_reply, ticket.status_changed.
- Body: JSON with event, at, ticket, device and message, or a text message of the form {text} for Slack style endpoints.
- Signature: when a secret is set, the X-Signature header carries sha256= followed by the HMAC-SHA256 of the raw body.
- Delivery: up to three attempts, ten seconds each. Results are recorded in the audit table.

Replies written on the Tickets page are pushed to the device (ticket:reply and ticket:status) so its ticket window refreshes.

## Branding

getBranding returns the company name, support email and phone number saved in Settings. The ticket window shows them as the contact for tickets.

## Limits of this version

- Attachments are refused with a message, because the client encrypts files before upload and the algorithm is not yet implemented here.
- Ticket statuses are open, in_progress, resolved and closed. The client label mapping has not been checked.
- Email delivery is not implemented.
- submitTicket does not carry a device key, so it accepts a ticket for any known device ID of the right account, limited to ten per device per hour.
