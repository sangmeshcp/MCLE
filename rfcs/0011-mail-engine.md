# RFC 0011: Mail engine for captured email and SMS (W2.2)

- Status: draft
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
`Host::clock`, IDs through `Host::ids`.

```rust
pub enum Channel { Email, Sms }

pub struct Outbound {
    pub channel: Channel,
    pub source: ResourceId,            // sending identity, for events and IAM audit
    pub from: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub reply_to: Vec<String>,
    pub subject: Option<String>,
    pub text: Option<String>,
    pub html: Option<String>,
    pub raw: Option<Vec<u8>>,          // MIME as submitted
    pub headers: Vec<(String, String)>,
    pub tags: BTreeMap<String, String>,
}

/// Decided by the facade: simulator addresses are a vendor convention.
pub enum Outcome { Delivered, Bounced { permanent: bool }, Complained, Suppressed }

pub struct Captured {
    pub id: String,
    pub service: String,               // "ses", "sns", "emaildata", ...
    pub message: Outbound,
    #[serde(with = "time::serde::rfc3339")]
    pub created: OffsetDateTime,
    pub recipients: Vec<(String, Outcome)>,
}

pub struct Identity { pub name: String, pub verified: bool, pub attributes: Value }
pub struct Template { pub name: String, pub subject: String, pub text: String, pub html: String }

pub enum MailError {
    UnknownIdentity(String), NotVerified(String), Invalid(String),
    TooLarge { limit: usize }, TooManyRecipients { limit: usize },
    TemplateMissing(String), TemplateVariableMissing(String), QuotaExceeded,
}

impl MailEngine {
    pub fn new(host: &Host) -> Self;
    pub fn put_identity(&self, sb: &SandboxId, scope: &Scope, id: Identity) -> Result<(), MailError>;
    pub fn put_template(&self, sb: &SandboxId, scope: &Scope, t: Template) -> Result<(), MailError>;
    pub fn render(&self, sb: &SandboxId, scope: &Scope, name: &str, data: &Value)
        -> Result<Rendered, MailError>;
    pub fn send(&self, sb: &SandboxId, scope: &Scope, m: Outbound,
                outcome: &dyn Fn(&str) -> Outcome) -> Result<Captured, MailError>;
    pub fn list(&self, sb: &SandboxId, filter: &MailFilter) -> Vec<Captured>;
    pub fn suppress(&self, sb: &SandboxId, scope: &Scope, address: &str, on: bool);
}
impl mcle_sdk::Engine for MailEngine { /* name, reset */ }
```

Scope is part of the store key, so identities in one account or subscription are not visible in
another. The engine never builds vendor strings (ARNs, simulator domains, error codes).

### Facades

| Facade | Operations (first cut) |
|---|---|
| SES v1 (query) | `VerifyEmailIdentity`, `VerifyDomainIdentity`, identity get/list/delete, `SendEmail`, `SendRawEmail`, template CRUD, `SendTemplatedEmail`, `SendBulkTemplatedEmail` |
| SES v2 (rest-json) | email identities, `SendEmail` (simple, raw, template), templates, suppression list, configuration sets with event destinations |
| SNS | `Publish` with `PhoneNumber`, SMS attributes, `CheckIfPhoneNumberIsOptedOut`, `OptInPhoneNumber` |
| Azure Communication | ARM `communicationServices`, `emailServices`, domains; data plane `emails:send` and its operation status (LRO) |
| OCI Email Delivery | senders, email domains, suppressions, HTTP submit `[VERIFY submission API shape]` |

SES v1 and v2 both sign as `ses`; route shapes differ (form `Action` against `/v2/email/...`), so
the existing score-based routing separates them. SNS SMS stays in the SNS crate and calls the
engine directly. An unsupported option (dedicated IP pools, DKIM signing behavior, S/MIME) is
rejected with the vendor's validation error, never accepted and dropped.

Simulated outcomes: the SES facades map `success@`, `bounce@`, `complaint@` and
`suppressionlist@simulator.amazonses.com` as SES does; every other address is `Delivered`.
Other clouds use their vendor's test addresses where documented `[VERIFY]`.

Identities follow the cloud: a send from an unknown identity fails. Verification is immediate on
create (there is no mail to click).

### Delivery events

The engine publishes `CloudEvent`s `mail:delivery`, `mail:bounce` and `mail:complaint` with
`source` set to the identity. Each facade subscribes, builds its vendor's notification JSON and
sends it to the configured destination (SNS topic, EventBridge bus, Event Grid). Delivery to the
destination uses `Invoker` (RFC 0012), with the vendor's service principal (for example
`ses.amazonaws.com`), so IAM, faults and coverage apply. If RFC 0012 is not accepted, it uses
`mcle_engine_pubsub::relay::send`, as S3 notifications do today, and IAM is not evaluated on that
hop; the service page must say so.

### Inspection

`MailEngine` implements the RFC 0007 inspection trait `[VERIFY name once 0007 is written]`.
`GET /_mcle/mailbox?channel=&to=&from=&since=` returns `Captured` as JSON, scoped by the sandbox
header. `DELETE /_mcle/mailbox` clears the sandbox. `raw` is base64. `mcle inspect mailbox` reads
the same endpoint.

### Cloud-agnostic rule

`cargo xtask check-deps` already forbids cloud dependencies. Channel, outcome and event kinds are
neutral; anything vendor-shaped lives in a facade.

### Persistence

Namespaces `mail-messages`, `mail-identities`, `mail-templates`, `mail-suppressions` in
`StateStore`, so `mcle state export/import` covers them without a new snapshot version
(decision 0006). Messages are stored inline, bounded by the limits below.

## Security

- Nothing leaves the machine: the crate has no network dependency and there is no relay, SMTP
  client or "forward to" setting. Adding one needs its own RFC.
- Limits: message size at the vendor's documented maximum `[VERIFY per API]`, 50 recipients per
  SES send `[VERIFY]`, and per sandbox 1,000 messages or 64 MiB, oldest evicted first.
- CR or LF in an address, subject or header name or value is rejected (header injection).
- HTML and attachments are stored as data. They are only served as JSON, never as `text/html`.
- Recursion: a notification topic subscribed by a function that sends mail can loop. The bus
  already bounds attempts, not cycles; a per-sandbox rate cap (100 sends per second of MCLE
  clock) returns the vendor's throttling error.
- The mailbox holds real content such as reset links. It follows the `/_mcle` exposure rules; a
  non-loopback `--bind` exposes it, which the docs must state.

## Testing

No Docker or egress. Unit tests in the engine with `ManualClock` and seeded IDs. SDK tests in
`tests/sdk` with boto3 (`ses`, `sesv2`, `sns`), `azure-communication-email` `[VERIFY test
requirement]` and `oci`, each L2 operation marked `verifies(L2)`. IAM allow and deny under
`--iam enforce` (`ses:SendEmail` on the identity ARN). Terraform fixtures: `aws_ses_email_identity`,
`aws_sesv2_email_identity`, `azurerm_communication_service`, `oci_email_sender`.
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

1. **SMTP listener** (`WireServer`) for apps that use SES or OCI SMTP? *Recommend* a later PR,
   opt-in, port 0 supported, same capture path, no relay.
2. **Template language.** *Recommend* `{{name}}` and dotted paths only; reject block helpers
   with a validation error.
3. **SES sandbox mode** (recipients must be verified too)? *Recommend* off; not needed for tests.
4. **IBM Event Notifications email/SMS.** *Recommend* a follow-up: it already has a service
   excerpt and only needs to call the engine.
