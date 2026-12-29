#![forbid(unsafe_code)]
//! `POST /sms` on the mail engine's SMS channel.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_engine_mail::{acs, Channel, Limits, MailEngine, MailError, Outbound, Outcome};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, Inspector, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::sync::Arc;

const MAX_RECIPIENTS: usize = 100;
const MAX_CHARACTERS: usize = 2048;

pub struct SmsData {
    mail: MailEngine,
    /// The answer given to each repeatability request id.
    sent: Store<Value>,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(SmsData {
        mail: MailEngine::new(host),
        sent: Store::new(host.state.clone(), "acs-sms-sent"),
        host: host.clone(),
    })
}

fn bad(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message.into()).with_code("BadRequest")
}

/// An E.164 number.
fn is_number(s: &str) -> bool {
    s.strip_prefix('+')
        .is_some_and(|d| (7..=15).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit()))
}

impl SmsData {
    fn send(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let body = &input.body;
        let from = body["from"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| bad("The From field is required."))?;
        let message = body["message"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| bad("The Message field is required."))?;
        if message.chars().count() > MAX_CHARACTERS {
            return Err(bad("The message is too long."));
        }
        let recipients = body["smsRecipients"]
            .as_array()
            .filter(|r| !r.is_empty() && r.len() <= MAX_RECIPIENTS)
            .ok_or_else(|| bad("smsRecipients needs 1 to 100 entries."))?;
        let tag = body["smsSendOptions"]["tag"].as_str();
        let mut value = Vec::new();
        for recipient in recipients {
            let to = recipient["to"].as_str().unwrap_or_default();
            if !is_number(to) {
                value.push(json!({"to": to, "httpStatusCode": 400, "successful": false,
                                  "errorMessage": "Invalid To phone number format."}));
                continue;
            }
            let repeat = recipient["repeatabilityRequestId"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 64);
            if let Some(mut done) = repeat.and_then(|id| self.sent.get(&ctx.sandbox, id)) {
                done["repeatabilityResult"] = json!("accepted");
                value.push(done);
                continue;
            }
            let id = self.host.ids.uuid().to_string();
            let outbound = Outbound {
                channel: Channel::Sms,
                from: from.to_string(),
                to: vec![to.to_string()],
                text: Some(message.to_string()),
                tags: tag
                    .map(|t| ("tag".to_string(), t.to_string()))
                    .into_iter()
                    .collect(),
                ..Outbound::default()
            };
            let limits = Limits {
                bytes: 4 * MAX_CHARACTERS + 1024,
                recipients: 1,
            };
            self.mail
                .send(
                    &ctx.sandbox,
                    &acs::scope(),
                    "smsdata",
                    id.clone(),
                    outbound,
                    limits,
                    &|_| Outcome::Delivered,
                )
                .map_err(|e| match e {
                    MailError::RateExceeded => {
                        CloudError::throttled("Too many requests.").with_code("TooManyRequests")
                    }
                    e => bad(e.to_string()),
                })?;
            let item = json!({"to": to, "messageId": id, "httpStatusCode": 202,
                              "successful": true});
            if let Some(repeat) = repeat {
                self.sent.put(&ctx.sandbox, repeat, &item)?;
            }
            value.push(item);
        }
        Ok(OpOutput::json_status(202, json!({ "value": value })))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for SmsData {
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
        match self.op_meta(op).name {
            "Sms_Send" => self.send(ctx, &input),
            other => Err(CloudError::not_implemented("smsdata", other)),
        }
    }
}
