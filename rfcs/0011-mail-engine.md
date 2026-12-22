# RFC 0011: Mail engine for captured email and SMS (W2.2)

- Status: accepted (2026-12-22)
- Author: Sangamesh patil
- Affects: new `engines/mail`; new facades `services/aws/{ses,sesv2}`,
  `services/azure/{communication,emaildata}`, `services/oci/email`; `services/aws/sns` (SMS);
  `mcle-gateway` (`/_mcle/mailbox`, through the RFC 0007 inspection trait). DESIGN §6, §11, §12.3.

## Motivation

Applications send sign-up, reset and alert mail. MCLE has no email or SMS service, and
`/_mcle/mailbox` (DESIGN §7.5) returns 404. DESIGN §11 already names the engine: captured
outbound messages plus an inspection API. It is a new engine trait surface, so it needs an RFC.

## Design

### Engine

`engines/mail` depends only on `mcle-sdk`. State goes through `Host::state`, time through
`Host::clock`; facades mint message IDs, because their formats are vendor conventions. It has no
network code.

`Outbound` is a message (channel, source identity, from, to/cc/bcc, reply-to, subject, text,
html, raw MIME, headers, tags, attachments). `Outcome` is what became of one recipient:
`delivered`, `bounced`, `complained`, `suppressed`, or `failed` with a reason (accepted and then
dropped, such as a template that did not render). `MailEngine` keeps captured messages,
identities, templates and the suppression list, matches a sender against verified addresses and
domains (parents included), renders templates, parses MIME, and checks limits before
`send(sandbox, scope, service, id, message, limits, outcome)` captures a message.

Scope is part of the store key, so identities in one account or subscription are not visible in
another. The engine never builds vendor strings (ARNs, simulator domains, error codes).

### Facades

| Facade | Operations (first cut) |
|---|---|
| SES v1 (query) | `VerifyEmailIdentity`, `VerifyDomainIdentity`, identity get/list/delete, `SendEmail`, `SendRawEmail`, template CRUD, `SendTemplatedEmail`, `SendBulkTemplatedEmail` |
| SES v2 (rest-json) | email identities, `SendEmail` (simple, raw, template), templates, suppression list, configuration sets with event destinations |
| SNS | `Publish` with `PhoneNumber` or to an `sms` subscription, SMS attributes, `CheckIfPhoneNumberIsOptedOut`, `OptInPhoneNumber` |
| Azure Communication | ARM `communicationServices`, `emailServices`, domains; data plane `emails:send` and its operation status (LRO) |
| OCI Email Delivery | senders, email domains, suppressions, `SubmitEmail` and `SubmitRawEmail` (`/20220926/actions/...`, confirmed against the official Python SDK 2.193.0) |

SES v1 and v2 both sign as `ses`; route shapes differ (form `Action` against `/v2/email/...`), so
the existing score-based routing separates them. SNS SMS stays in the SNS crate and calls the
engine directly. An unsupported option (dedicated IP pools, DKIM signing behavior, SMS delivery
logging) is rejected with a validation or not-implemented error, never accepted and dropped. The
logic SES v1 and v2 share lives in `clouds/aws`, because a service crate cannot depend on another.

Simulated outcomes: the SES facades map `success@`, `bounce@`, `complaint@` and
`suppressionlist@simulator.amazonses.com` as SES does; every other address is `Delivered`.
The other clouds report every recipient delivered, except OCI suppressions.

Identities follow the cloud: a send from an unknown identity fails. Verification is immediate on
create (there is no mail to click). A template that lacks a value is accepted, as SES accepts it,
and captured with outcome `failed`; nothing is delivered.

### Delivery events

The engine publishes nothing: an outcome is decided by the facade when it sends, so the facade
that owns the destination configuration reports it. The shared SES module builds the send,
delivery, bounce, complaint and rendering-failure notifications and hands them to SNS or
EventBridge with `mcle_engine_pubsub::relay::send`, as S3 notifications do. IAM is not evaluated
on that hop; RFC 0012 (`Invoker`) is still a draft. Azure Event Grid delivery reports are not
implemented.

### Inspection

RFC 0007's `Inspector` gains one defaulted method:

```rust
fn mailbox(&self, sandbox: &SandboxId, clear: bool) -> Vec<serde_json::Value>;
```

It returns the captured messages as the rows the endpoint reports and, with `clear`, removes
them. The gateway therefore needs no dependency on the engine. `MailEngine` implements it and
every sending facade returns the engine from `inspector()`; the gateway drops duplicate rows
by message ID. No new SDK type and no other SDK, engine-trait or core change is needed.

`GET /_mcle/mailbox?channel=&cloud=&service=&from=&to=&since=&limit=` returns an array, oldest
first, of at most 1000 rows, scoped by the sandbox header. `from` and `to` (which also searches
cc and bcc) match substrings, `since` is RFC 3339. Each row has `id`, `cloud`, `service`,
`channel`, `from`, `to`, `cc`, `bcc`, `reply_to`, `subject`, `text`, `html`, `raw` (base64 or
null), `headers` (`[{name, value}]`), `tags`, `attachments` (`filename`, `content_type`,
`size`, base64 `content`), `time` and `recipients` (`address`, `outcome`, and `permanent` or
`reason`). `DELETE /_mcle/mailbox` clears the sandbox. `mcle inspect mailbox` reads the same
endpoint. Request headers, signatures and keys are never part of a row; the content of a
message is returned as the code under test submitted it.

### Cloud-agnostic rule

`cargo xtask check-deps` already forbids cloud dependencies. Channel, outcome and event kinds are
neutral; anything vendor-shaped lives in a facade.

### Persistence

Namespaces `mail-messages`, `mail-index`, `mail-identities`, `mail-templates`,
`mail-suppressions` (and facade records such as `sns-sms-attributes`) in
`StateStore`, so `mcle state export/import` covers them without a new snapshot version
(decision 0006). Messages are stored inline, bounded by the limits below.

## Security

- Nothing leaves the machine: the crate has no network dependency and there is no relay, SMTP
  client or "forward to" setting. Adding one needs its own RFC.
- Limits: message size and recipient count at the vendor's documented maximum (decision 0049),
  40 MiB at most, and per sandbox 1,000 messages or 64 MiB, oldest evicted first. MIME is
  bounded too: 64 KiB of headers per part, 200 headers, 100 parts, 8 levels.
- CR or LF in an address, subject or header name or value is rejected (header injection).
- HTML and attachments are stored as data. They are only served as JSON, never as `text/html`.
- Recursion: a notification topic subscribed by a function that sends mail can loop. The bus
  already bounds attempts, not cycles; a per-sandbox rate cap (100 messages per real second,
  because a fixed test clock never moves) returns the vendor's throttling error.
- The mailbox holds real content such as reset links. It follows the `/_mcle` exposure rules; a
  non-loopback `--bind` exposes it, which the docs must state.

## Testing

No Docker or egress. Unit tests in the engine with `ManualClock` and seeded IDs. SDK tests in
`tests/sdk` with boto3 (`ses`, `sesv2`, `sns`), `azure-communication-email`,
`azure-mgmt-communication` and `oci`, each L2 operation marked `verifies(L2)`. IAM allow and deny under
`--iam enforce` (`ses:SendEmail` on the identity ARN). Terraform fixtures: `aws_ses_email_identity`,
`aws_sesv2_email_identity`, `aws_sns_sms_preferences`, `azurerm_communication_service`,
`azurerm_email_communication_service_domain`, `oci_email_sender`. A source check asserts that the
engine and the facades that feed it have no network code.
Cross-service: SES send to the bounce address → SNS → SQS.

## Alternatives

- **Put mail inside `engines/pubsub`:** SMS would fit, but identities, templates and suppression
  would not.
- **Run an SMTP catcher sidecar:** needs Docker and does not cover the HTTP APIs.
- **A generic L1 CRUD SES:** sends would succeed with nothing to assert on.

## Migration

Additive. PRs in order:

1. `engines/mail` and `/_mcle/mailbox` (after RFC 0007). *Accept:* a unit test sends, lists,
   exports, imports and resets; `check-deps` passes.
2. SES v2, then v1. *Accept:* boto3 sends appear in the mailbox; unverified sender raises
   `MessageRejected`; `--strict=L2` exits `0`.
3. Delivery events and SNS SMS. *Accept:* bounce address produces a notification in SQS; SMS
   appears with `channel=sms`.
4. Azure Communication Email. *Accept:* the SDK poller completes; message visible.
5. OCI Email Delivery. *Accept:* sender CRUD and a submit visible in the mailbox.

## Open questions

Accepted with each recommendation below: no SMTP listener, `{{name}}` templates, SES sandbox
mode off, IBM later.

1. **SMTP listener** (`WireServer`) for apps that use SES or OCI SMTP? *Recommend* a later PR,
   opt-in, port 0 supported, same capture path, no relay.
2. **Template language.** *Recommend* `{{name}}` and dotted paths only; reject block helpers
   with a validation error.
3. **SES sandbox mode** (recipients must be verified too)? *Recommend* off; not needed for tests.
4. **IBM Event Notifications email/SMS.** *Recommend* a follow-up: it already has a service
   excerpt and only needs to call the engine.
