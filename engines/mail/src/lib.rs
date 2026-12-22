#![forbid(unsafe_code)]
//! Captured outbound email and SMS (RFC 0011). Facades check identities, keep templates and
//! suppressions, and hand accepted messages to [`MailEngine::send`]. Nothing is delivered:
//! this crate has no network code.

pub mod acs;
pub mod address;
pub mod mime;
pub mod template;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mcle_sdk::{Host, Inspector, SandboxId, Scope, Store};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Instant;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const MESSAGES: &str = "mail-messages";
const INDEX: &str = "mail-index";
const IDENTITIES: &str = "mail-identities";
const TEMPLATES: &str = "mail-templates";
const SUPPRESSIONS: &str = "mail-suppressions";

/// Per sandbox; the oldest messages are dropped first.
const MAX_MESSAGES: usize = 1000;
const MAX_BYTES: usize = 64 * 1024 * 1024;
/// Messages per second and sandbox, so a notification loop stops. Counted in real time: a
/// fixed test clock would otherwise never open a new window.
const MAX_RATE: u32 = 100;
/// No service accepts a larger message than this.
pub const MAX_MESSAGE: usize = 40 * 1024 * 1024;

static WRITE: Mutex<()> = Mutex::new(());
static RATE: Mutex<BTreeMap<(usize, String), (Instant, u32)>> = Mutex::new(BTreeMap::new());

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    #[default]
    Email,
    Sms,
}

mod b64 {
    use super::B64;
    use base64::Engine as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&B64.encode(v))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        B64.decode(s).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub filename: Option<String>,
    pub content_type: String,
    #[serde(with = "b64")]
    pub content: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Outbound {
    pub channel: Channel,
    /// The sending identity, as the facade names it.
    pub source: Option<String>,
    pub from: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub reply_to: Vec<String>,
    pub subject: Option<String>,
    pub text: Option<String>,
    pub html: Option<String>,
    /// MIME as submitted, base64.
    pub raw: Option<String>,
    pub headers: Vec<(String, String)>,
    pub tags: BTreeMap<String, String>,
    pub attachments: Vec<Attachment>,
}

/// What became of one recipient. The facade decides: simulator addresses are a vendor's
/// convention.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "lowercase")]
pub enum Outcome {
    Delivered,
    Bounced {
        permanent: bool,
    },
    Complained,
    Suppressed,
    /// Accepted by the API and then dropped, for example by a template that did not render.
    Failed {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Recipient {
    pub address: String,
    #[serde(flatten)]
    pub outcome: Outcome,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Captured {
    pub id: String,
    pub cloud: String,
    /// "ses", "sns", "emaildata", ...
    pub service: String,
    pub message: Outbound,
    #[serde(with = "time::serde::rfc3339")]
    pub created: OffsetDateTime,
    pub recipients: Vec<Recipient>,
}

impl Captured {
    /// The row `GET /_mcle/mailbox` reports.
    pub fn row(&self) -> Value {
        let m = &self.message;
        let mut row = Map::new();
        row.insert("id".into(), self.id.clone().into());
        row.insert("cloud".into(), self.cloud.clone().into());
        row.insert("service".into(), self.service.clone().into());
        row.insert("channel".into(), json!(m.channel));
        row.insert("from".into(), m.from.clone().into());
        row.insert("to".into(), json!(m.to));
        row.insert("cc".into(), json!(m.cc));
        row.insert("bcc".into(), json!(m.bcc));
        row.insert("reply_to".into(), json!(m.reply_to));
        row.insert("subject".into(), json!(m.subject));
        row.insert("text".into(), json!(m.text));
        row.insert("html".into(), json!(m.html));
        row.insert("raw".into(), json!(m.raw));
        let headers: Vec<Value> = m
            .headers
            .iter()
            .map(|(k, v)| json!({"name": k, "value": v}))
            .collect();
        row.insert("headers".into(), headers.into());
        row.insert("tags".into(), json!(m.tags));
        let attachments: Vec<Value> = m
            .attachments
            .iter()
            .map(|a| {
                json!({"filename": a.filename, "content_type": a.content_type,
                       "size": a.content.len(), "content": B64.encode(&a.content)})
            })
            .collect();
        row.insert("attachments".into(), attachments.into());
        row.insert(
            "time".into(),
            self.created.format(&Rfc3339).unwrap_or_default().into(),
        );
        row.insert("recipients".into(), json!(self.recipients));
        Value::Object(row)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Identity {
    pub name: String,
    pub verified: bool,
    #[serde(default)]
    pub attributes: Value,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Template {
    pub name: String,
    pub subject: String,
    pub text: String,
    pub html: String,
    #[serde(default)]
    pub attributes: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rendered {
    pub subject: String,
    pub text: Option<String>,
    pub html: Option<String>,
}

impl Template {
    pub fn check(&self) -> Result<(), MailError> {
        [&self.subject, &self.text, &self.html]
            .iter()
            .try_for_each(|t| template::check(t))
    }

    pub fn render(&self, data: &Value) -> Result<Rendered, MailError> {
        let part = |t: &str, html: bool| -> Result<Option<String>, MailError> {
            if t.is_empty() {
                return Ok(None);
            }
            template::render(t, data, html).map(Some)
        };
        let subject = part(&self.subject, false)?.unwrap_or_default();
        address::check_field("the subject", &subject)?;
        Ok(Rendered {
            subject,
            text: part(&self.text, false)?,
            html: part(&self.html, true)?,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum MailError {
    /// The sender is not an identity of this scope, or not a verified one.
    NotVerified(String),
    InvalidAddress(String),
    Invalid(String),
    TooLarge {
        limit: usize,
    },
    TooManyRecipients {
        limit: usize,
    },
    NoRecipients,
    TemplateMissing(String),
    TemplateVariableMissing(String),
    RateExceeded,
}

impl std::fmt::Display for MailError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MailError::NotVerified(a) => write!(f, "identity {a} is not verified"),
            MailError::InvalidAddress(a) => write!(f, "invalid address {a}"),
            MailError::Invalid(m) => f.write_str(m),
            MailError::TooLarge { limit } => {
                write!(f, "the message is larger than {limit} bytes")
            }
            MailError::TooManyRecipients { limit } => {
                write!(f, "more than {limit} recipients")
            }
            MailError::NoRecipients => f.write_str("no recipients"),
            MailError::TemplateMissing(n) => write!(f, "template {n} does not exist"),
            MailError::TemplateVariableMissing(n) => {
                write!(f, "no value for template variable {n}")
            }
            MailError::RateExceeded => f.write_str("sending rate exceeded"),
        }
    }
}

impl std::error::Error for MailError {}

/// The service's documented bounds on one message.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub bytes: usize,
    pub recipients: usize,
}

#[derive(Default, Serialize, Deserialize)]
struct Index {
    next: u64,
    entries: Vec<(String, usize)>,
}

#[derive(Clone)]
pub struct MailEngine {
    host: Host,
    messages: Store<Captured>,
    index: Store<Index>,
    identities: Store<Identity>,
    templates: Store<Template>,
    suppressions: Store<Value>,
}

fn lock() -> std::sync::MutexGuard<'static, ()> {
    WRITE.lock().unwrap_or_else(|p| p.into_inner())
}

fn key(scope: &Scope, name: &str) -> String {
    format!("{}\n{name}", scope.key())
}

fn size(m: &Outbound) -> usize {
    let text = |t: &Option<String>| t.as_ref().map_or(0, String::len);
    text(&m.subject)
        + text(&m.text)
        + text(&m.html)
        + m.attachments.iter().map(|a| a.content.len()).sum::<usize>()
        + m.headers
            .iter()
            .map(|(k, v)| k.len() + v.len())
            .sum::<usize>()
}

/// The decoded length of a raw message stored as base64.
fn raw_len(raw: &str) -> usize {
    raw.len() / 4 * 3 - raw.bytes().rev().take_while(|&b| b == b'=').count()
}

impl MailEngine {
    pub fn new(host: &Host) -> Self {
        MailEngine {
            host: host.clone(),
            messages: Store::new(host.state.clone(), MESSAGES),
            index: Store::new(host.state.clone(), INDEX),
            identities: Store::new(host.state.clone(), IDENTITIES),
            templates: Store::new(host.state.clone(), TEMPLATES),
            suppressions: Store::new(host.state.clone(), SUPPRESSIONS),
        }
    }

    pub fn put_identity(&self, sb: &SandboxId, scope: &Scope, id: &Identity) {
        let name = id.name.to_ascii_lowercase();
        let _ = self.identities.put(sb, &key(scope, &name), id);
    }

    /// Identity names are case-insensitive, as domains are.
    pub fn identity(&self, sb: &SandboxId, scope: &Scope, name: &str) -> Option<Identity> {
        self.identities
            .get(sb, &key(scope, &name.to_ascii_lowercase()))
    }

    pub fn delete_identity(&self, sb: &SandboxId, scope: &Scope, name: &str) -> Option<Identity> {
        self.identities
            .delete(sb, &key(scope, &name.to_ascii_lowercase()))
    }

    pub fn identities(&self, sb: &SandboxId, scope: &Scope) -> Vec<Identity> {
        self.identities
            .list(sb, &key(scope, ""))
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    /// The verified identity that covers `address`: the mailbox itself, its domain or a parent
    /// of its domain.
    pub fn sender(&self, sb: &SandboxId, scope: &Scope, address: &str) -> Option<Identity> {
        let mailbox = address::mailbox_of(address).to_ascii_lowercase();
        let verified = |n: &str| self.identity(sb, scope, n).filter(|i| i.verified);
        let mut domain = mailbox.rsplit_once('@')?.1;
        if let Some(i) = verified(&mailbox) {
            return Some(i);
        }
        loop {
            if let Some(i) = verified(domain) {
                return Some(i);
            }
            domain = domain.split_once('.')?.1;
        }
    }

    pub fn put_template(
        &self,
        sb: &SandboxId,
        scope: &Scope,
        t: &Template,
    ) -> Result<(), MailError> {
        t.check()?;
        let _ = self.templates.put(sb, &key(scope, &t.name), t);
        Ok(())
    }

    pub fn template(&self, sb: &SandboxId, scope: &Scope, name: &str) -> Option<Template> {
        self.templates.get(sb, &key(scope, name))
    }

    pub fn delete_template(&self, sb: &SandboxId, scope: &Scope, name: &str) -> bool {
        self.templates.delete(sb, &key(scope, name)).is_some()
    }

    pub fn templates(&self, sb: &SandboxId, scope: &Scope) -> Vec<Template> {
        self.templates
            .list(sb, &key(scope, ""))
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    pub fn render(
        &self,
        sb: &SandboxId,
        scope: &Scope,
        name: &str,
        data: &Value,
    ) -> Result<Rendered, MailError> {
        self.template(sb, scope, name)
            .ok_or_else(|| MailError::TemplateMissing(name.to_string()))?
            .render(data)
    }

    pub fn suppress(&self, sb: &SandboxId, scope: &Scope, address: &str, record: &Value) {
        let k = key(scope, &address.to_ascii_lowercase());
        let _ = self.suppressions.put(sb, &k, record);
    }

    pub fn unsuppress(&self, sb: &SandboxId, scope: &Scope, address: &str) -> bool {
        let k = key(scope, &address.to_ascii_lowercase());
        self.suppressions.delete(sb, &k).is_some()
    }

    pub fn suppression(&self, sb: &SandboxId, scope: &Scope, address: &str) -> Option<Value> {
        self.suppressions
            .get(sb, &key(scope, &address.to_ascii_lowercase()))
    }

    pub fn suppressions(&self, sb: &SandboxId, scope: &Scope) -> Vec<Value> {
        self.suppressions
            .list(sb, &key(scope, ""))
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    /// Checks a message without capturing it.
    pub fn check(&self, m: &Outbound, limits: Limits) -> Result<(), MailError> {
        let recipients = m.to.len() + m.cc.len() + m.bcc.len();
        if recipients == 0 {
            return Err(MailError::NoRecipients);
        }
        if recipients > limits.recipients {
            return Err(MailError::TooManyRecipients {
                limit: limits.recipients,
            });
        }
        if m.channel == Channel::Email {
            for a in [&m.from]
                .into_iter()
                .chain(&m.to)
                .chain(&m.cc)
                .chain(&m.bcc)
                .chain(&m.reply_to)
            {
                address::check_address(a)?;
            }
        }
        if let Some(s) = &m.subject {
            address::check_field("the subject", s)?;
        }
        for (k, v) in &m.headers {
            address::check_header_name(k)?;
            address::check_field("a header value", v)?;
        }
        let limit = limits.bytes.min(MAX_MESSAGE);
        let raw = m.raw.as_deref().map_or(0, raw_len);
        if size(m) > limit || raw > limit {
            return Err(MailError::TooLarge { limit });
        }
        Ok(())
    }

    /// Captures `m` as sent through `service`, asking `outcome` about each recipient that is
    /// not suppressed.
    #[allow(clippy::too_many_arguments)]
    pub fn send(
        &self,
        sb: &SandboxId,
        scope: &Scope,
        service: &str,
        id: String,
        m: Outbound,
        limits: Limits,
        outcome: &dyn Fn(&str) -> Outcome,
    ) -> Result<Captured, MailError> {
        self.check(&m, limits)?;
        let recipients =
            m.to.iter()
                .chain(&m.cc)
                .chain(&m.bcc)
                .map(|a| {
                    let mailbox = address::mailbox_of(a).to_string();
                    let outcome = if self.suppression(sb, scope, &mailbox).is_some() {
                        Outcome::Suppressed
                    } else {
                        outcome(&mailbox)
                    };
                    Recipient {
                        address: mailbox,
                        outcome,
                    }
                })
                .collect();
        let captured = Captured {
            id,
            cloud: scope.cloud().as_str().to_string(),
            service: service.to_string(),
            message: m,
            created: self.host.clock.now(),
            recipients,
        };
        self.store(sb, &captured)?;
        Ok(captured)
    }

    fn throttle(&self, sb: &SandboxId) -> Result<(), MailError> {
        // Keyed by store as well, so two emulators in one process do not share a window.
        let owner = std::sync::Arc::as_ptr(&self.host.state).cast::<u8>() as usize;
        let mut rate = RATE.lock().unwrap_or_else(|p| p.into_inner());
        let window = rate
            .entry((owner, sb.0.clone()))
            .or_insert_with(|| (Instant::now(), 0));
        if window.0.elapsed().as_secs() >= 1 {
            *window = (Instant::now(), 0);
        }
        if window.1 >= MAX_RATE {
            return Err(MailError::RateExceeded);
        }
        window.1 += 1;
        Ok(())
    }

    fn store(&self, sb: &SandboxId, c: &Captured) -> Result<(), MailError> {
        let _guard = lock();
        let mut index = self.index.get(sb, "").unwrap_or_default();
        self.throttle(sb)?;
        let key = format!("{:020}", index.next);
        index.next += 1;
        let bytes = size(&c.message) + c.message.raw.as_ref().map_or(0, String::len);
        index.entries.push((key.clone(), bytes));
        let mut total: usize = index.entries.iter().map(|e| e.1).sum();
        while index.entries.len() > MAX_MESSAGES || (total > MAX_BYTES && index.entries.len() > 1) {
            let (old, size) = index.entries.remove(0);
            total -= size;
            self.messages.delete(sb, &old);
        }
        self.messages
            .put(sb, &key, c)
            .map_err(|e| MailError::Invalid(e.message))?;
        let _ = self.index.put(sb, "", &index);
        Ok(())
    }

    /// The captured messages of a sandbox, oldest first.
    pub fn list(&self, sb: &SandboxId) -> Vec<Captured> {
        self.messages
            .list(sb, "")
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    pub fn clear(&self, sb: &SandboxId) {
        let _guard = lock();
        for (k, _) in self.messages.list(sb, "") {
            self.messages.delete(sb, &k);
        }
        self.index.delete(sb, "");
    }
}

impl mcle_sdk::Engine for MailEngine {
    fn name(&self) -> &'static str {
        "mail"
    }
}

impl Inspector for MailEngine {
    fn mailbox(&self, sandbox: &SandboxId, clear: bool) -> Vec<Value> {
        let rows = self.list(sandbox).iter().map(Captured::row).collect();
        if clear {
            self.clear(sandbox);
        }
        rows
    }
}
