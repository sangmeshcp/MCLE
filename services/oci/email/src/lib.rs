#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mcle_cloud_oci::ocid::{self, Kind, Ocids};
use mcle_cloud_oci::DEFAULT_TENANCY;
use mcle_engine_mail::{address, mime, Identity, Limits, MailEngine, MailError, Outbound, Outcome};
use mcle_sdk::{
    CloudAdapter, CloudError, CloudId, Host, Inspector, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

static KINDS: [Kind; 3] = [
    Kind::new("Sender", "Senders", "senderId", "emailsender", "ACTIVE"),
    Kind::new(
        "EmailDomain",
        "EmailDomains",
        "emailDomainId",
        "emaildomain",
        "ACTIVE",
    ),
    Kind::new(
        "Suppression",
        "Suppressions",
        "suppressionId",
        "emailsuppression",
        "ACTIVE",
    ),
];
const SENDER: usize = 0;
const SUPPRESSION: usize = 2;

const LIMITS: Limits = Limits {
    bytes: 2 * 1024 * 1024,
    recipients: 50,
};

/// Approved senders, email domains and suppressions are OCID records; senders and
/// suppressions are mirrored into the mail engine, which the submit operations use.
pub struct Email {
    ocids: Ocids,
    mail: MailEngine,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Email {
        ocids: Ocids::new(host),
        mail: MailEngine::new(host),
        host: host.clone(),
    })
}

/// Senders and suppressions apply across a tenancy's compartments.
fn mail_scope(ctx: &RequestContext) -> Scope {
    let tenancy = match &ctx.scope {
        Scope::Oci { tenancy, .. } => tenancy.clone(),
        _ => DEFAULT_TENANCY.into(),
    };
    Scope::Ext {
        cloud: CloudId::OCI,
        parts: vec!["email".into(), tenancy],
    }
}

fn error(e: MailError) -> CloudError {
    match e {
        MailError::TooLarge { .. } => ocid::invalid(e.to_string()).with_status(413),
        MailError::RateExceeded => {
            CloudError::throttled("Too many requests.").with_code("TooManyRequests")
        }
        e => ocid::invalid(e.to_string()),
    }
}

fn required<'a>(v: &'a Value, field: &str) -> Result<&'a str, CloudError> {
    v.as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ocid::invalid(format!("{field} is required")))
}

fn addresses(v: &Value, field: &str) -> Result<Vec<String>, CloudError> {
    let items = match v {
        Value::Null => return Ok(Vec::new()),
        Value::Array(a) => a,
        _ => return Err(ocid::invalid(format!("{field} must be a list"))),
    };
    items.iter().map(|a| mailbox(a, field)).collect()
}

/// `{email, name}` as one header address.
fn mailbox(v: &Value, field: &str) -> Result<String, CloudError> {
    let email = required(&v["email"], &format!("{field}.email"))?;
    match v["name"].as_str().filter(|n| !n.is_empty()) {
        Some(name) => {
            address::check_field("a display name", name).map_err(error)?;
            Ok(format!("\"{}\" <{email}>", name.replace(['"', '\\'], "")))
        }
        None => Ok(email.to_string()),
    }
}

impl Email {
    fn create(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let (_, kind) = ocid::classify(&KINDS, op).ok_or_else(|| CloudError::internal("kind"))?;
        let mut body = input.body.as_object().cloned().unwrap_or_default();
        required(&input.body["compartmentId"], "compartmentId")?;
        let key = if kind.noun == "EmailDomain" {
            "name"
        } else {
            "emailAddress"
        };
        let mut value = required(&input.body[key], key)?.to_ascii_lowercase();
        if key == "emailAddress" {
            value = address::check_address(&value).map_err(error)?;
        }
        body.insert(key.into(), json!(value));
        if self
            .ocids
            .all(ctx, kind, None)
            .iter()
            .any(|r| r[key] == value.as_str())
        {
            return Err(
                ocid::conflict(format!("{} {value} already exists", kind.noun)).with_status(409),
            );
        }
        fill(kind, &mut body);
        let made = self.ocids.create(ctx, kind, body)?;
        let scope = mail_scope(ctx);
        match kind.noun {
            "Sender" => self.mail.put_identity(
                &ctx.sandbox,
                &scope,
                &Identity {
                    name: value,
                    verified: true,
                    attributes: json!({ "id": made["id"] }),
                },
            ),
            "Suppression" => self.mail.suppress(&ctx.sandbox, &scope, &value, &made),
            _ => {}
        }
        let request = self.ocids.work_request(ctx, kind, "CREATED", &made)?;
        Ok(ocid::one(made).with_header(ocid::WORK_REQUEST, request))
    }

    fn delete(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let (_, kind) = ocid::classify(&KINDS, op).ok_or_else(|| CloudError::internal("kind"))?;
        let old = self
            .ocids
            .get(ctx, kind, input.param(kind.param).unwrap_or_default())?;
        let out = self.standard(ctx, op, input)?;
        let address = old["emailAddress"].as_str().unwrap_or_default();
        let scope = mail_scope(ctx);
        if kind.noun == KINDS[SENDER].noun {
            self.mail.delete_identity(&ctx.sandbox, &scope, address);
        } else if kind.noun == KINDS[SUPPRESSION].noun {
            self.mail.unsuppress(&ctx.sandbox, &scope, address);
        }
        Ok(out)
    }

    fn standard(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        self.ocids
            .serve_work_requests(ctx, op, input)
            .or_else(|| self.ocids.serve(ctx, &KINDS, op, input, &|_, _| Ok(())))
            .unwrap_or_else(|| Err(CloudError::not_implemented("email", op)))
    }

    /// The approved sender `from` in `compartment`, or a refusal.
    fn approved(
        &self,
        ctx: &RequestContext,
        from: &str,
        compartment: &str,
    ) -> Result<(), CloudError> {
        let approved = self
            .mail
            .sender(&ctx.sandbox, &mail_scope(ctx), from)
            .and_then(|i| {
                let id = i.attributes["id"].as_str()?.to_string();
                self.ocids.get(ctx, &KINDS[SENDER], &id).ok()
            })
            .is_some_and(|s| s["compartmentId"] == compartment);
        if approved {
            return Ok(());
        }
        Err(ocid::invalid(format!(
            "Authorization failed: {from} is not an approved sender in the compartment."
        )))
    }

    fn submit(
        &self,
        ctx: &RequestContext,
        message: Outbound,
        id: Option<&str>,
    ) -> Result<OpOutput, CloudError> {
        let region = Ocids::region(ctx);
        let id = match id.filter(|i| !i.is_empty()) {
            Some(id) => id.to_string(),
            None => format!(
                "<{}@{region}.rp.oracleemaildelivery.com>",
                self.host.ids.uuid()
            ),
        };
        address::check_field("messageId", &id).map_err(error)?;
        let captured = self
            .mail
            .send(
                &ctx.sandbox,
                &mail_scope(ctx),
                "email",
                id,
                message,
                LIMITS,
                &|_| Outcome::Delivered,
            )
            .map_err(error)?;
        let suppressed: Vec<Value> = captured
            .recipients
            .iter()
            .filter(|r| r.outcome == Outcome::Suppressed)
            .map(|r| json!({ "email": r.address }))
            .collect();
        Ok(OpOutput::json(json!({
            "messageId": captured.id,
            "envelopeId": self.host.ids.hex(32),
            "suppressedRecipients": suppressed,
        })))
    }

    fn submit_email(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let body = &input.body;
        let from = &body["sender"]["senderAddress"];
        let sender = required(&from["email"], "sender.senderAddress.email")?;
        let compartment = required(&body["sender"]["compartmentId"], "sender.compartmentId")?;
        address::check_address(sender).map_err(error)?;
        self.approved(ctx, sender, compartment)?;
        let text = body["bodyText"].as_str().map(str::to_string);
        let html = body["bodyHtml"].as_str().map(str::to_string);
        if text.is_none() && html.is_none() {
            return Err(ocid::invalid("bodyText or bodyHtml is required"));
        }
        let to = &body["recipients"];
        let headers = body["headerFields"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
            .collect();
        let message = Outbound {
            from: mailbox(from, "sender.senderAddress")?,
            to: addresses(&to["to"], "recipients.to")?,
            cc: addresses(&to["cc"], "recipients.cc")?,
            bcc: addresses(&to["bcc"], "recipients.bcc")?,
            reply_to: addresses(&body["replyTo"], "replyTo")?,
            subject: Some(required(&body["subject"], "subject")?.to_string()),
            text,
            html,
            headers,
            ..Outbound::default()
        };
        self.submit(ctx, message, body["messageId"].as_str())
    }

    fn submit_raw(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let header = |name: &str| {
            input
                .header(name)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| ocid::invalid(format!("the {name} header is required")))
        };
        let sender = header("sender")?;
        address::check_address(sender).map_err(error)?;
        self.approved(ctx, sender, header("compartment-id")?)?;
        let parsed = mime::parse(&input.raw, LIMITS.bytes).map_err(error)?;
        let from = parsed
            .from
            .ok_or_else(|| ocid::invalid("the message has no From header"))?;
        // The From header is what recipients see, so it must be an approved sender too.
        self.approved(ctx, &from, header("compartment-id")?)?;
        let message = Outbound {
            from,
            to: address::split_list(header("recipients")?),
            reply_to: parsed.reply_to,
            subject: parsed.subject,
            text: parsed.text,
            html: parsed.html,
            headers: parsed.headers,
            attachments: parsed.attachments,
            raw: Some(B64.encode(&input.raw)),
            ..Outbound::default()
        };
        self.submit(ctx, message, None)
    }
}

fn fill(kind: &Kind, body: &mut Map<String, Value>) {
    let extra = match kind.noun {
        "Sender" => json!({"isSpf": false}),
        "EmailDomain" => json!({"isSpf": false, "domainVerificationStatus": "VERIFIED"}),
        _ => json!({"reason": "MANUAL"}),
    };
    ocid::defaults(body, extra);
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Email {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }
    fn inspector(&self) -> Option<&dyn Inspector> {
        Some(&self.mail)
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match self.op_meta(op).name {
            "SubmitEmail" => self.submit_email(ctx, &input),
            "SubmitRawEmail" => self.submit_raw(ctx, &input),
            n @ ("CreateSender" | "CreateEmailDomain" | "CreateSuppression") => {
                self.create(ctx, n, &input)
            }
            n @ ("DeleteSender" | "DeleteEmailDomain" | "DeleteSuppression") => {
                self.delete(ctx, n, &input)
            }
            "ListEmailDomains" => Ok(OpOutput::json(
                json!({"items": self.ocids.list(ctx, &KINDS[1], &input)}),
            )),
            n @ ("ListWorkRequestErrors" | "ListWorkRequestLogs") => self
                .standard(ctx, n, &input)
                .map(|_| OpOutput::json(json!({"items": []}))),
            n => self.standard(ctx, n, &input),
        }
    }
}
