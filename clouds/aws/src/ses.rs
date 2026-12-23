//! What SES v1 and v2 share: identities, the mailbox simulator, configuration sets and the
//! events their destinations receive. The two facades only map shapes onto this.

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mcle_engine_mail::{
    address, mime, Captured, Channel, Identity, Limits, MailEngine, MailError, Outbound, Outcome,
    Template,
};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, Host, RequestContext, Scope, Store};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use time::format_description::well_known::Rfc3339;

const CONFIG_SETS: &str = "ses-configuration-sets";
const SIMULATOR: &str = "simulator.amazonses.com";

/// Which API the caller speaks; they name the same failures differently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Api {
    V1,
    V2,
}

/// SES limits: 50 recipients, 10 MB through the v1 API and 40 MB through v2.
pub fn limits(api: Api) -> Limits {
    Limits {
        bytes: match api {
            Api::V1 => 10 * 1024 * 1024,
            Api::V2 => mcle_engine_mail::MAX_MESSAGE,
        },
        recipients: 50,
    }
}

/// The mailbox simulator, which also accepts `+label` suffixes.
pub fn simulate(address: &str) -> Outcome {
    let Some((local, domain)) = address.rsplit_once('@') else {
        return Outcome::Delivered;
    };
    if !domain.eq_ignore_ascii_case(SIMULATOR) {
        return Outcome::Delivered;
    }
    match local
        .split('+')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "bounce" => Outcome::Bounced { permanent: true },
        "complaint" => Outcome::Complained,
        "suppressionlist" => Outcome::Suppressed,
        _ => Outcome::Delivered,
    }
}

fn err(kind: ErrorKind, code: &str, message: impl Into<String>) -> CloudError {
    CloudError::new(kind, message.into()).with_code(code)
}

/// A request option this emulator does not act on.
pub fn unsupported(what: &str) -> CloudError {
    CloudError::new(
        ErrorKind::NotImplemented,
        format!("MCLE: ses {what} is not implemented (fidelity L0). See STATUS.md."),
    )
}

/// Fails on any of `keys` that the request sets to something other than an empty default.
pub fn reject(body: &Value, keys: &[&str]) -> Result<(), CloudError> {
    fn set(v: &Value) -> bool {
        match v {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::String(s) => !s.is_empty() && s != "false",
            Value::Array(a) => !a.is_empty(),
            Value::Object(o) => o.values().any(set),
            Value::Number(_) => true,
        }
    }
    match keys.iter().find(|k| set(&body[**k])) {
        Some(k) => Err(unsupported(k)),
        None => Ok(()),
    }
}

pub fn invalid(api: Api, message: impl Into<String>) -> CloudError {
    let code = match api {
        Api::V1 => "InvalidParameterValue",
        Api::V2 => "BadRequestException",
    };
    err(ErrorKind::InvalidArgument, code, message)
}

pub fn not_found(api: Api, v1_code: &str, message: impl Into<String>) -> CloudError {
    match api {
        // Query services answer a missing entity with 400.
        Api::V1 => err(ErrorKind::InvalidArgument, v1_code, message),
        Api::V2 => err(ErrorKind::NotFound, "NotFoundException", message),
    }
}

pub fn exists(api: Api, message: impl Into<String>) -> CloudError {
    match api {
        Api::V1 => err(ErrorKind::InvalidArgument, "AlreadyExists", message),
        Api::V2 => err(
            ErrorKind::InvalidArgument,
            "AlreadyExistsException",
            message,
        ),
    }
}

pub fn template_missing(api: Api, name: &str) -> CloudError {
    not_found(
        api,
        "TemplateDoesNotExist",
        format!("Template {name} does not exist."),
    )
}

pub fn config_set_missing(api: Api, name: &str) -> CloudError {
    not_found(
        api,
        "ConfigurationSetDoesNotExist",
        format!("Configuration set <{name}> does not exist."),
    )
}

pub fn scope_parts(scope: &Scope) -> (&str, &str) {
    match scope {
        Scope::Aws { account, region } => (account, region),
        _ => ("000000000000", "us-east-1"),
    }
}

pub fn identity_arn(scope: &Scope, name: &str) -> String {
    let (account, region) = scope_parts(scope);
    format!("arn:aws:ses:{region}:{account}:identity/{name}")
}

pub fn map_error(api: Api, scope: &Scope, e: MailError) -> CloudError {
    let (_, region) = scope_parts(scope);
    let region = region.to_ascii_uppercase();
    match e {
        MailError::NotVerified(a) => err(
            ErrorKind::InvalidArgument,
            "MessageRejected",
            format!(
                "Email address is not verified. The following identities failed the check in region {region}: {a}"
            ),
        ),
        MailError::InvalidAddress(a) => invalid(api, format!("Invalid email address<{a}>.")),
        MailError::Invalid(m) => invalid(api, m),
        MailError::TooLarge { limit } => invalid(
            api,
            format!("Message length is more than {limit} bytes long."),
        ),
        MailError::TooManyRecipients { .. } => invalid(api, "Recipient count exceeds 50."),
        MailError::NoRecipients => invalid(api, "Missing required header 'To'."),
        MailError::TemplateMissing(n) => template_missing(api, &n),
        MailError::TemplateVariableMissing(n) => {
            let code = match api {
                Api::V1 => "MissingRenderingAttribute",
                Api::V2 => "BadRequestException",
            };
            err(
                ErrorKind::InvalidArgument,
                code,
                format!("Attribute '{n}' is not present in the rendering data."),
            )
        }
        MailError::RateExceeded => {
            let code = match api {
                Api::V1 => "Throttling",
                Api::V2 => "TooManyRequestsException",
            };
            err(ErrorKind::Throttled, code, "Maximum sending rate exceeded.")
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Destination {
    pub enabled: bool,
    /// `SEND`, `DELIVERY`, `BOUNCE`, ...
    pub types: Vec<String>,
    pub sns_topic: Option<String>,
    pub event_bus: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ConfigSet {
    pub name: String,
    pub sending_disabled: bool,
    pub tags: Vec<Value>,
    pub destinations: BTreeMap<String, Destination>,
}

/// One accepted send, before MIME and templates are applied.
#[derive(Default)]
pub struct SendRequest {
    /// The envelope sender (v1 `Source`, v2 `FromEmailAddress`).
    pub source: Option<String>,
    pub message: Outbound,
    /// MIME to read; its headers fill whatever `message` leaves empty.
    pub raw: Option<Vec<u8>>,
    pub config_set: Option<String>,
    /// A template that did not render: the message is accepted and dropped.
    pub failure: Option<(String, String)>,
}

#[derive(Clone)]
pub struct Ses {
    pub mail: MailEngine,
    pub host: Host,
    sets: Store<ConfigSet>,
}

impl Ses {
    pub fn new(host: &Host) -> Self {
        Ses {
            mail: MailEngine::new(host),
            host: host.clone(),
            sets: Store::new(host.state.clone(), CONFIG_SETS),
        }
    }

    fn set_key(ctx: &RequestContext, name: &str) -> String {
        format!("{}\n{name}", ctx.scope.key())
    }

    pub fn config_set(&self, ctx: &RequestContext, name: &str) -> Option<ConfigSet> {
        self.sets.get(&ctx.sandbox, &Self::set_key(ctx, name))
    }

    pub fn config_sets(&self, ctx: &RequestContext) -> Vec<ConfigSet> {
        self.sets
            .list(&ctx.sandbox, &Self::set_key(ctx, ""))
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    pub fn put_config_set(&self, ctx: &RequestContext, set: &ConfigSet) -> Result<(), CloudError> {
        self.sets
            .put(&ctx.sandbox, &Self::set_key(ctx, &set.name), set)
    }

    pub fn delete_config_set(&self, ctx: &RequestContext, name: &str) -> bool {
        self.sets
            .delete(&ctx.sandbox, &Self::set_key(ctx, name))
            .is_some()
    }

    /// Creates (or re-verifies) an identity. There is no mail to click, so it is verified.
    pub fn verify(&self, ctx: &RequestContext, name: &str, tags: Vec<Value>) -> Identity {
        let existing = self.mail.identity(&ctx.sandbox, &ctx.scope, name);
        let kind = if name.contains('@') {
            "EMAIL_ADDRESS"
        } else {
            "DOMAIN"
        };
        let identity = existing.unwrap_or_else(|| Identity {
            name: name.to_string(),
            verified: true,
            attributes: json!({"type": kind, "token": self.host.ids.alnum(43), "tags": tags}),
        });
        self.mail.put_identity(&ctx.sandbox, &ctx.scope, &identity);
        identity
    }

    pub fn check_identity_name(&self, api: Api, name: &str) -> Result<(), CloudError> {
        let ok = if name.contains('@') {
            address::check_address(name).is_ok_and(|m| m == name)
        } else {
            name.len() <= 253
                && name.split('.').count() > 1
                && name.split('.').all(|l| {
                    !l.is_empty()
                        && l.len() <= 63
                        && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                })
        };
        if ok {
            Ok(())
        } else {
            Err(invalid(api, format!("Invalid identity<{name}>.")))
        }
    }

    pub fn put_template(
        &self,
        api: Api,
        ctx: &RequestContext,
        t: Template,
        create: bool,
    ) -> Result<(), CloudError> {
        let name_ok = !t.name.is_empty()
            && t.name.len() <= 64
            && t.name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !name_ok || t.subject.is_empty() {
            let code = match api {
                Api::V1 => "InvalidTemplate",
                Api::V2 => "BadRequestException",
            };
            return Err(err(
                ErrorKind::InvalidArgument,
                code,
                "A template needs a name of letters, digits, '-' or '_' and a subject.",
            ));
        }
        let found = self
            .mail
            .template(&ctx.sandbox, &ctx.scope, &t.name)
            .is_some();
        if create && found {
            return Err(exists(api, format!("Template {} already exists.", t.name)));
        }
        if !create && !found {
            return Err(template_missing(api, &t.name));
        }
        self.mail
            .put_template(&ctx.sandbox, &ctx.scope, &t)
            .map_err(|e| {
                let mut e = map_error(api, &ctx.scope, e);
                if api == Api::V1 {
                    e.code = "InvalidTemplate".into();
                }
                e
            })
    }

    /// Template data is a JSON object in a string.
    pub fn template_data(&self, api: Api, data: Option<&str>) -> Result<Value, CloudError> {
        let value: Result<Value, _> = serde_json::from_str(data.unwrap_or("{}"));
        match value {
            Ok(v) if v.is_object() => Ok(v),
            _ => Err(invalid(api, "Template data must be a JSON object.")),
        }
    }

    /// Fills `request` from a template. A missing value does not fail the call: SES accepts
    /// the message and drops it with a rendering failure.
    pub fn apply_template(
        &self,
        api: Api,
        ctx: &RequestContext,
        template: &Template,
        data: &Value,
        request: &mut SendRequest,
    ) -> Result<(), CloudError> {
        match template.render(data) {
            Ok(r) => {
                request.message.subject = Some(r.subject);
                request.message.text = r.text;
                request.message.html = r.html;
                Ok(())
            }
            Err(e @ MailError::TemplateVariableMissing(_)) => {
                request.failure = Some((template.name.clone(), e.to_string()));
                Ok(())
            }
            Err(e) => Err(map_error(api, &ctx.scope, e)),
        }
    }

    pub fn template(
        &self,
        api: Api,
        ctx: &RequestContext,
        name: &str,
    ) -> Result<Template, CloudError> {
        self.mail
            .template(&ctx.sandbox, &ctx.scope, name)
            .ok_or_else(|| template_missing(api, name))
    }

    pub fn now(&self) -> String {
        self.host.clock.now().format(&Rfc3339).unwrap_or_default()
    }

    fn check_sender(&self, ctx: &RequestContext, from: &str) -> Result<Identity, MailError> {
        address::check_address(from)?;
        self.mail
            .sender(&ctx.sandbox, &ctx.scope, from)
            .ok_or_else(|| MailError::NotVerified(address::mailbox_of(from).to_string()))
    }

    /// Validates, captures and reports a send. Returns the message ID.
    pub fn send(
        &self,
        api: Api,
        ctx: &RequestContext,
        send: SendRequest,
    ) -> Result<String, CloudError> {
        let fail = |e| map_error(api, &ctx.scope, e);
        let limits = limits(api);
        let set = match &send.config_set {
            Some(name) => Some(
                self.config_set(ctx, name)
                    .ok_or_else(|| config_set_missing(api, name))?,
            ),
            None => None,
        };
        if set.as_ref().is_some_and(|s| s.sending_disabled) {
            let code = match api {
                Api::V1 => "ConfigurationSetSendingPausedException",
                Api::V2 => "SendingPausedException",
            };
            return Err(err(
                ErrorKind::InvalidArgument,
                code,
                "Sending is disabled for this configuration set.",
            ));
        }
        let mut message = send.message;
        let mut senders: Vec<String> = send.source.iter().cloned().collect();
        if let Some(raw) = &send.raw {
            let parsed = mime::parse(raw, limits.bytes).map_err(fail)?;
            let from = parsed.from.clone().or_else(|| send.source.clone());
            message.from = from.ok_or_else(|| invalid(api, "Missing required header 'From'."))?;
            senders.push(message.from.clone());
            for name in ["Sender", "Return-Path"] {
                if let Some(v) = parsed.header(name).filter(|v| *v != "<>") {
                    senders.push(v.to_string());
                }
            }
            // Explicit destinations are the envelope; the headers only describe it.
            if message.to.is_empty() && message.cc.is_empty() && message.bcc.is_empty() {
                message.to = parsed.to.clone();
                message.cc = parsed.cc.clone();
                message.bcc = parsed.bcc.clone();
            }
            message.reply_to = parsed.reply_to;
            message.subject = parsed.subject;
            message.text = parsed.text;
            message.html = parsed.html;
            message.headers = parsed.headers;
            message.attachments = parsed.attachments;
            message.raw = Some(B64.encode(raw));
        } else {
            senders.push(message.from.clone());
        }
        if senders.is_empty() || message.from.is_empty() {
            return Err(invalid(api, "Missing final '@domain'."));
        }
        let mut identity = None;
        for s in &senders {
            identity = Some(self.check_sender(ctx, s).map_err(fail)?);
        }
        message.channel = Channel::Email;
        message.source = identity.map(|i| identity_arn(&ctx.scope, &i.name));
        let now = self.host.clock.now();
        let id = format!(
            "0100{:012x}-{}-000000",
            now.unix_timestamp_nanos() / 1_000_000,
            self.host.ids.uuid()
        );
        let failure = send.failure.clone();
        let outcome = |a: &str| match &failure {
            Some((_, reason)) => Outcome::Failed {
                reason: reason.clone(),
            },
            None => simulate(a),
        };
        let captured = self
            .mail
            .send(
                &ctx.sandbox,
                &ctx.scope,
                "ses",
                id.clone(),
                message,
                limits,
                &outcome,
            )
            .map_err(fail)?;
        if let Some(set) = set {
            self.publish(
                ctx,
                &set,
                &captured,
                send.failure.as_ref().map(|f| f.0.as_str()),
            );
        }
        Ok(id)
    }

    /// Sends the events of one message to the set's destinations. The hop is not subject to
    /// IAM: there is no invoker for service principals yet (RFC 0012).
    fn publish(
        &self,
        ctx: &RequestContext,
        set: &ConfigSet,
        sent: &Captured,
        template: Option<&str>,
    ) {
        for (kind, detail_type, key, detail) in events(sent, template) {
            let (account, _) = scope_parts(&ctx.scope);
            let m = &sent.message;
            let mut tags: Map<String, Value> = m
                .tags
                .iter()
                .map(|(k, v)| (k.clone(), json!([v])))
                .collect();
            tags.insert("ses:configuration-set".into(), json!([set.name]));
            let mut event = json!({
                "eventType": detail_type,
                "mail": {
                    "timestamp": sent.created.format(&Rfc3339).unwrap_or_default(),
                    "messageId": sent.id,
                    "source": m.from,
                    "sourceArn": m.source,
                    "sendingAccountId": account,
                    "destination": sent.recipients.iter().map(|r| &r.address).collect::<Vec<_>>(),
                    "tags": tags,
                },
            });
            event[key] = detail;
            let text = event.to_string();
            for d in set.destinations.values() {
                if !d.enabled || !d.types.iter().any(|t| t == kind) {
                    continue;
                }
                if let Some(topic) = &d.sns_topic {
                    mcle_engine_pubsub::relay::send(
                        &self.host,
                        ctx,
                        &ctx.scope,
                        "aws:sns:Publish",
                        topic,
                        json!({"TopicArn": topic, "Message": text}),
                    );
                }
                if let Some(bus) = &d.event_bus {
                    mcle_engine_pubsub::relay::send(
                        &self.host,
                        ctx,
                        &ctx.scope,
                        "aws:events:PutEvents",
                        bus,
                        json!({"Entries": [{
                            "Source": "aws.ses",
                            "DetailType": format!("Email {detail_type}"),
                            "Detail": text,
                            "EventBusName": bus,
                            "Resources": [m.source],
                        }]}),
                    );
                }
            }
        }
    }
}

/// `(event type, event name, member, detail)` for everything that happened to a message.
fn events(
    sent: &Captured,
    template: Option<&str>,
) -> Vec<(&'static str, &'static str, &'static str, Value)> {
    let at = sent.created.format(&Rfc3339).unwrap_or_default();
    if let Some(Outcome::Failed { reason }) = sent.recipients.first().map(|r| &r.outcome) {
        return vec![(
            "RENDERING_FAILURE",
            "Rendering Failure",
            "failure",
            json!({"errorMessage": reason, "templateName": template}),
        )];
    }
    let mut out = vec![("SEND", "Send", "send", json!({}))];
    let pick = |f: fn(&Outcome) -> bool| -> Vec<&str> {
        sent.recipients
            .iter()
            .filter(|r| f(&r.outcome))
            .map(|r| r.address.as_str())
            .collect()
    };
    let delivered = pick(|o| *o == Outcome::Delivered);
    if !delivered.is_empty() {
        out.push((
            "DELIVERY",
            "Delivery",
            "delivery",
            json!({"timestamp": at, "recipients": delivered,
                   "smtpResponse": "250 2.6.0 Message received"}),
        ));
    }
    for (suppressed, sub_type, status) in [
        (false, "General", "5.1.1"),
        (true, "OnAccountSuppressionList", "5.1.1"),
    ] {
        let hit = if suppressed {
            pick(|o| *o == Outcome::Suppressed)
        } else {
            pick(|o| matches!(o, Outcome::Bounced { .. }))
        };
        if hit.is_empty() {
            continue;
        }
        let recipients: Vec<Value> = hit
            .iter()
            .map(|a| json!({"emailAddress": a, "action": "failed", "status": status}))
            .collect();
        out.push((
            "BOUNCE",
            "Bounce",
            "bounce",
            json!({"bounceType": "Permanent", "bounceSubType": sub_type,
                   "bouncedRecipients": recipients, "timestamp": at, "feedbackId": sent.id}),
        ));
    }
    let complained = pick(|o| *o == Outcome::Complained);
    if !complained.is_empty() {
        let recipients: Vec<Value> = complained
            .iter()
            .map(|a| json!({"emailAddress": a}))
            .collect();
        out.push((
            "COMPLAINT",
            "Complaint",
            "complaint",
            json!({"complainedRecipients": recipients, "complaintFeedbackType": "abuse",
                   "timestamp": at, "feedbackId": sent.id}),
        ));
    }
    out
}

/// The strings of a list member, or nothing.
pub fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Tags given as `[{Name, Value}]`.
pub fn message_tags(api: Api, v: &Value) -> Result<BTreeMap<String, String>, CloudError> {
    let ok = |s: &str| {
        !s.is_empty()
            && s.len() <= 256
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-.@:".contains(c))
    };
    v.as_array()
        .into_iter()
        .flatten()
        .map(|t| match (t["Name"].as_str(), t["Value"].as_str()) {
            (Some(k), Some(v)) if ok(k) && ok(v) => Ok((k.to_string(), v.to_string())),
            _ => Err(invalid(api, "Invalid message tag.")),
        })
        .collect()
}
