#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mcle_engine_mail::{
    acs, address, Attachment, Limits, MailEngine, MailError, Outbound, Outcome,
};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, Inspector, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::sync::Arc;

/// The service's documented bounds: a 10 MB request and 50 recipients.
const LIMITS: Limits = Limits {
    bytes: 10 * 1024 * 1024,
    recipients: 50,
};

/// `emails:send` on the mail engine, with the send operation the SDK polls.
pub struct EmailData {
    mail: MailEngine,
    operations: Store<Value>,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(EmailData {
        mail: MailEngine::new(host),
        operations: Store::new(host.state.clone(), "acs-email-operations"),
        host: host.clone(),
    })
}

fn bad(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message.into()).with_code("BadRequest")
}

fn error(e: MailError) -> CloudError {
    match e {
        MailError::TooLarge { .. } => bad(e.to_string()).with_status(413),
        MailError::RateExceeded => {
            CloudError::throttled("Too many requests.").with_code("TooManyRequests")
        }
        e => bad(e.to_string()),
    }
}

fn addresses(v: &Value, what: &str) -> Result<Vec<String>, CloudError> {
    let items = match v {
        Value::Null => return Ok(Vec::new()),
        Value::Array(a) => a,
        _ => return Err(bad(format!("{what} must be a list."))),
    };
    items
        .iter()
        .map(|a| {
            let address = a["address"]
                .as_str()
                .ok_or_else(|| bad(format!("{what} entries need an address.")))?;
            let name = a["displayName"].as_str().unwrap_or_default();
            if name.is_empty() {
                return Ok(address.to_string());
            }
            address::check_field("a display name", name).map_err(error)?;
            Ok(format!("\"{}\" <{address}>", name.replace(['"', '\\'], "")))
        })
        .collect()
}

fn attachments(v: &Value) -> Result<Vec<Attachment>, CloudError> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|a| {
            let name = a["name"]
                .as_str()
                .ok_or_else(|| bad("Attachments need a name."))?;
            address::check_field("a file name", name).map_err(error)?;
            let content_type = a["contentType"]
                .as_str()
                .ok_or_else(|| bad("Attachments need a contentType."))?;
            let content = a["contentInBase64"]
                .as_str()
                .and_then(|c| B64.decode(c).ok())
                .ok_or_else(|| bad("Attachments need base64 contentInBase64."))?;
            Ok(Attachment {
                filename: Some(name.to_string()),
                content_type: content_type.to_string(),
                content,
            })
        })
        .collect()
}

impl EmailData {
    fn send(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let body = &input.body;
        let id = input
            .header("operation-id")
            .filter(|v| !v.is_empty() && v.len() <= 64)
            .map_or_else(|| self.host.ids.uuid().to_string(), str::to_string);
        let accepted = |id: &str| {
            let location = format!(
                "{}/emails/operations/{id}?api-version={}",
                ctx.public_base_url.trim_end_matches('/'),
                ctx.api_version.as_deref().unwrap_or("2025-09-01")
            );
            OpOutput::json_status(202, json!({"id": id, "status": "Running"}))
                .with_header("operation-location", location)
                .with_header("retry-after", "1")
        };
        // A repeated operation id is the same send.
        if self.operations.get(&ctx.sandbox, &id).is_some() {
            return Ok(accepted(&id));
        }
        let sender = body["senderAddress"]
            .as_str()
            .ok_or_else(|| bad("senderAddress is required."))?;
        address::check_address(sender).map_err(error)?;
        let scope = acs::scope();
        if self.mail.sender(&ctx.sandbox, &scope, sender).is_none() {
            return Err(CloudError::new(
                ErrorKind::NotFound,
                "The specified sender domain has not been linked.",
            )
            .with_code("DomainNotLinked"));
        }
        let content = &body["content"];
        let subject = content["subject"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| bad("content.subject is required."))?;
        let text = content["plainText"].as_str().map(str::to_string);
        let html = content["html"].as_str().map(str::to_string);
        if text.is_none() && html.is_none() {
            return Err(bad("content needs plainText or html."));
        }
        let recipients = &body["recipients"];
        let headers = body["headers"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
            .collect();
        let message = Outbound {
            from: sender.to_string(),
            to: addresses(&recipients["to"], "recipients.to")?,
            cc: addresses(&recipients["cc"], "recipients.cc")?,
            bcc: addresses(&recipients["bcc"], "recipients.bcc")?,
            reply_to: addresses(&body["replyTo"], "replyTo")?,
            subject: Some(subject.to_string()),
            text,
            html,
            headers,
            attachments: attachments(&body["attachments"])?,
            ..Outbound::default()
        };
        self.mail
            .send(
                &ctx.sandbox,
                &scope,
                "emaildata",
                id.clone(),
                message,
                LIMITS,
                &|_| Outcome::Delivered,
            )
            .map_err(error)?;
        self.operations
            .put(&ctx.sandbox, &id, &json!({"id": id, "status": "Succeeded"}))?;
        Ok(accepted(&id))
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for EmailData {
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
            "Email_Send" => self.send(ctx, &input),
            "Email_GetSendResult" => {
                let id = input.param("operationId").unwrap_or_default();
                self.operations
                    .get(&ctx.sandbox, id)
                    .map(OpOutput::json)
                    .ok_or_else(|| {
                        CloudError::not_found("The operation was not found.").with_code("NotFound")
                    })
            }
            other => Err(CloudError::not_implemented("emaildata", other)),
        }
    }
}
