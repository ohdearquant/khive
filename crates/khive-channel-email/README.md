# khive-channel-email

Email channel for the khive comm layer (ADR-056): polls an IMAP mailbox for
inbound messages and sends outbound mail over SMTP. Authenticates with OAuth2
(XOAUTH2) or basic auth. Built on `lettre` (SMTP) and `imap` (IMAP); no Graph
API dependency.

The channel is single-mailbox today. Multi-tenant, multi-provider operation is
under design in
[#371](https://github.com/ohdearquant/khive/issues/371).

## Configuration

All configuration is read from environment variables; see
[`.env.example`](.env.example) for the full, annotated template. The `kkernel`
binary loads `~/.khive/.env` at startup.

| Variable                              | Required | Default | Purpose                                                                                                                                                                                                                                                                                                                          |
| ------------------------------------- | -------- | ------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `KHIVE_EMAIL_TRUST_EXCHANGE_INTERNAL` | no       | `false` | Opt in to Exchange Online's same-tenant `AuthAs: Internal` stamp for same-domain maintainer messages. Use only when the mailbox is hosted by Exchange Online and its receiving boundary strips sender-supplied `X-MS-Exchange-Organization-AuthAs` headers. The operator must verify both conditions; khive does not check them. |

Inbound IMAP fetches use `RFC822.SIZE` before requesting bodies. Set
`KHIVE_EMAIL_IMAP_MAX_MESSAGE_BYTES` (default 25 MiB) and
`KHIVE_EMAIL_IMAP_MAX_PAGE_BYTES` (default 50 MiB) to limit memory used per
message and per poll page. The page limit must be at least the message limit.
Larger messages produce a quarantine marker without downloading the body;
messages deferred by the page limit resume on the next poll.

## Provider setup guides

- [Exchange Online / Microsoft 365 (OAuth)](docs/exchange-online-oauth-setup.md)
- [Gmail / Google Workspace](docs/gmail-setup.md)

## SMTP delivery outcomes

SMTP sends distinguish a definite refusal from an uncertain delivery. After the
server replies exactly `354` to DATA, a missing or malformed final reply, an
intermediate final reply, or an exchange deadline returns
`ChannelError::DeliveryUnknown`. A final `2xx` accepts the message; final `4xx`
and `5xx` replies retain their transient and permanent per-message outcomes.
Unexpected positive DATA replies send no body and remain transient failures.

A failed or cancelled exchange discards its connection and never resends
internally. A later explicit connector call may reconnect, but that capability
does not authorize automatic retries of a message whose delivery is unknown.
The outbound coordinator handles uncertainty holds separately. SMTPUTF8,
8BITMIME, envelope recipients, Message-ID and body encoding remain unchanged.
