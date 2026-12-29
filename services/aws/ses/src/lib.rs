#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod extra;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mcle_cloud_aws::ses::{self, invalid, message_tags, reject, strings, Api, SendRequest, Ses};
use mcle_cloud_aws::{query, xml};
use mcle_engine_mail::{Identity, Outbound, Template};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, Inspector, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const API: Api = Api::V1;

/// The SES query API (`ses` v1) on the mail engine.
pub struct SesV1 {
    ses: Ses,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(SesV1 {
        ses: Ses::new(host),
    })
}

fn required<'a>(body: &'a Value, path: &[&str]) -> Result<&'a str, CloudError> {
    path.iter()
        .fold(body, |v, k| &v[*k])
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            invalid(
                API,
                format!("Missing required parameter {}.", path.join(".")),
            )
        })
}

fn opt(v: &Value) -> Option<String> {
    v.as_str().map(str::to_string)
}

fn kind(i: &Identity) -> &str {
    i.attributes["type"].as_str().unwrap_or("EMAIL_ADDRESS")
}

fn template_of(body: &Value) -> Result<Template, CloudError> {
    let t = &body["Template"];
    Ok(Template {
        name: required(body, &["Template", "TemplateName"])?.to_string(),
        subject: opt(&t["SubjectPart"]).unwrap_or_default(),
        text: opt(&t["TextPart"]).unwrap_or_default(),
        html: opt(&t["HtmlPart"]).unwrap_or_default(),
        attributes: Value::Null,
    })
}

/// A query response whose `field` is a map, which XML writes as `entry` elements.
fn map_response(ctx: &RequestContext, field: &str, value: Value) -> OpOutput {
    let hint = format!("xml.map.{field}");
    let style = xml::Style {
        default_item: "member",
        hint: &|k| (k == hint).then_some("true"),
        rename: xml::same,
        wire: false,
    };
    let body = Value::Object(Map::from_iter([(field.to_string(), value)]));
    query::render_with(&ctx.op, "", &ctx.request_id, &body, &style)
}

impl SesV1 {
    fn envelope(&self, ctx: &RequestContext, body: &Value) -> Result<SendRequest, CloudError> {
        reject(
            body,
            &["SourceArn", "ReturnPathArn", "TemplateArn", "FromArn"],
        )?;
        let mut headers = Vec::new();
        if let Some(path) = body["ReturnPath"].as_str().filter(|s| !s.is_empty()) {
            if self
                .ses
                .mail
                .sender(&ctx.sandbox, &ctx.scope, path)
                .is_none()
            {
                let e = mcle_engine_mail::MailError::NotVerified(path.to_string());
                return Err(ses::map_error(API, &ctx.scope, e));
            }
            headers.push(("Return-Path".to_string(), path.to_string()));
        }
        let destination = &body["Destination"];
        Ok(SendRequest {
            source: opt(&body["Source"]),
            message: Outbound {
                from: opt(&body["Source"]).unwrap_or_default(),
                to: strings(&destination["ToAddresses"]),
                cc: strings(&destination["CcAddresses"]),
                bcc: strings(&destination["BccAddresses"]),
                reply_to: strings(&body["ReplyToAddresses"]),
                headers,
                tags: message_tags(API, &body["Tags"])?,
                ..Outbound::default()
            },
            config_set: opt(&body["ConfigurationSetName"]).filter(|s| !s.is_empty()),
            ..SendRequest::default()
        })
    }

    fn sent(&self, ctx: &RequestContext, request: SendRequest) -> Result<Value, CloudError> {
        let id = self.ses.send(API, ctx, request)?;
        Ok(json!({ "MessageId": id }))
    }

    fn templated(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let template = self
            .ses
            .template(API, ctx, required(body, &["Template"])?)?;
        let data = self.ses.template_data(API, body["TemplateData"].as_str())?;
        let mut request = self.envelope(ctx, body)?;
        self.ses
            .apply_template(API, ctx, &template, &data, &mut request)?;
        self.sent(ctx, request)
    }

    fn bulk(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let template = self
            .ses
            .template(API, ctx, required(body, &["Template"])?)?;
        let defaults = self
            .ses
            .template_data(API, body["DefaultTemplateData"].as_str())?;
        let source = required(body, &["Source"])?;
        if self
            .ses
            .mail
            .sender(&ctx.sandbox, &ctx.scope, source)
            .is_none()
        {
            let e = mcle_engine_mail::MailError::NotVerified(source.to_string());
            return Err(ses::map_error(API, &ctx.scope, e));
        }
        let destinations = body["Destinations"].as_array().cloned().unwrap_or_default();
        if destinations.is_empty() || destinations.len() > 50 {
            return Err(invalid(API, "Destinations must hold 1 to 50 entries."));
        }
        let mut statuses = Vec::new();
        for d in &destinations {
            let one = || -> Result<Value, CloudError> {
                let mut data = defaults.clone();
                let own = self
                    .ses
                    .template_data(API, d["ReplacementTemplateData"].as_str())?;
                if let (Some(into), Some(from)) = (data.as_object_mut(), own.as_object()) {
                    into.extend(from.clone());
                }
                let mut merged = body.clone();
                merged["Destination"] = d["Destination"].clone();
                merged["Tags"] = body["DefaultTags"].clone();
                let mut request = self.envelope(ctx, &merged)?;
                request
                    .message
                    .tags
                    .extend(message_tags(API, &d["ReplacementTags"])?);
                self.ses
                    .apply_template(API, ctx, &template, &data, &mut request)?;
                self.sent(ctx, request)
            };
            statuses.push(match one() {
                Ok(v) => json!({"Status": "Success", "MessageId": v["MessageId"]}),
                Err(e) => json!({"Status": e.code, "Error": e.message}),
            });
        }
        Ok(json!({ "Status": statuses }))
    }

    fn identities(&self, ctx: &RequestContext) -> Vec<Identity> {
        self.ses.mail.identities(&ctx.sandbox, &ctx.scope)
    }

    fn run(&self, ctx: &RequestContext, op: &str, body: &Value) -> Result<Value, CloudError> {
        let ses = &self.ses;
        let (sb, scope) = (&ctx.sandbox, &ctx.scope);
        Ok(match op {
            "VerifyEmailIdentity" | "VerifyEmailAddress" => {
                let address = required(body, &["EmailAddress"])?;
                ses.check_identity_name(API, address)?;
                if !address.contains('@') {
                    return Err(invalid(API, format!("Invalid email address<{address}>.")));
                }
                ses.verify(ctx, address, Vec::new());
                json!({})
            }
            "VerifyDomainIdentity" => {
                let domain = required(body, &["Domain"])?;
                ses.check_identity_name(API, domain)?;
                if domain.contains('@') {
                    return Err(invalid(API, format!("Invalid domain name<{domain}>.")));
                }
                let identity = ses.verify(ctx, domain, Vec::new());
                json!({"VerificationToken": identity.attributes["token"]})
            }
            "DeleteIdentity" => {
                ses.mail
                    .delete_identity(sb, scope, required(body, &["Identity"])?);
                json!({})
            }
            "DeleteVerifiedEmailAddress" => {
                ses.mail
                    .delete_identity(sb, scope, required(body, &["EmailAddress"])?);
                json!({})
            }
            "ListVerifiedEmailAddresses" => {
                let names: Vec<String> = self
                    .identities(ctx)
                    .into_iter()
                    .filter(|i| kind(i) == "EMAIL_ADDRESS")
                    .map(|i| i.name)
                    .collect();
                json!({ "VerifiedEmailAddresses": names })
            }
            "ListIdentities" => {
                let wanted = match body["IdentityType"].as_str() {
                    Some("EmailAddress") => Some("EMAIL_ADDRESS"),
                    Some("Domain") => Some("DOMAIN"),
                    _ => None,
                };
                let names: Vec<String> = self
                    .identities(ctx)
                    .into_iter()
                    .filter(|i| wanted.is_none_or(|w| kind(i) == w))
                    .map(|i| i.name)
                    .collect();
                json!({ "Identities": names })
            }
            "GetSendQuota" => {
                json!({"Max24HourSend": 50000.0, "MaxSendRate": 100.0, "SentLast24Hours": 0.0})
            }
            "CreateTemplate" | "UpdateTemplate" => {
                let mut t = template_of(body)?;
                let create = op == "CreateTemplate";
                t.attributes = match ses.mail.template(sb, scope, &t.name) {
                    Some(old) => old.attributes,
                    None => json!({"created": ses.now()}),
                };
                ses.put_template(API, ctx, t, create)?;
                json!({})
            }
            "GetTemplate" => {
                let t = ses.template(API, ctx, required(body, &["TemplateName"])?)?;
                let mut out = json!({"TemplateName": t.name, "SubjectPart": t.subject});
                for (k, v) in [("TextPart", t.text), ("HtmlPart", t.html)] {
                    if !v.is_empty() {
                        out[k] = v.into();
                    }
                }
                json!({ "Template": out })
            }
            "DeleteTemplate" => {
                ses.mail
                    .delete_template(sb, scope, required(body, &["TemplateName"])?);
                json!({})
            }
            "ListTemplates" => {
                let items: Vec<Value> = ses
                    .mail
                    .templates(sb, scope)
                    .into_iter()
                    .map(|t| json!({"Name": t.name, "CreatedTimestamp": t.attributes["created"]}))
                    .collect();
                json!({ "TemplatesMetadata": items })
            }
            "TestRenderTemplate" => {
                let t = ses.template(API, ctx, required(body, &["TemplateName"])?)?;
                let data = ses.template_data(API, body["TemplateData"].as_str())?;
                let r = t.render(&data).map_err(|e| ses::map_error(API, scope, e))?;
                let rendered = format!(
                    "Subject: {}\r\n\r\n{}{}",
                    r.subject,
                    r.text.unwrap_or_default(),
                    r.html.unwrap_or_default()
                );
                json!({ "RenderedTemplate": rendered })
            }
            "SendEmail" => {
                let mut request = self.envelope(ctx, body)?;
                let message = &body["Message"];
                request.message.subject =
                    Some(required(body, &["Message", "Subject", "Data"])?.to_string());
                request.message.text = opt(&message["Body"]["Text"]["Data"]);
                request.message.html = opt(&message["Body"]["Html"]["Data"]);
                required(body, &["Source"])?;
                self.sent(ctx, request)?
            }
            "SendRawEmail" => {
                let data = required(body, &["RawMessage", "Data"])?;
                let mut request = self.envelope(ctx, body)?;
                request.message.to = strings(&body["Destinations"]);
                request.raw = Some(
                    B64.decode(data)
                        .map_err(|_| invalid(API, "RawMessage.Data is not base64."))?,
                );
                self.sent(ctx, request)?
            }
            "SendTemplatedEmail" => self.templated(ctx, body)?,
            "SendBulkTemplatedEmail" => self.bulk(ctx, body)?,
            _ => return Err(CloudError::not_implemented("ses", op)),
        })
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for SesV1 {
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
        Some(&self.ses.mail)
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
        let name = self.op_meta(op).name;
        let body = &input.body;
        if let Some(done) = self.extra(ctx, name, body) {
            return done;
        }
        Ok(match name {
            "GetIdentityVerificationAttributes" => {
                let mut found = Map::new();
                for n in strings(&body["Identities"]) {
                    if let Some(i) = self.ses.mail.identity(&ctx.sandbox, &ctx.scope, &n) {
                        let mut attrs = json!({"VerificationStatus": "Success"});
                        if kind(&i) == "DOMAIN" {
                            attrs["VerificationToken"] = i.attributes["token"].clone();
                        }
                        found.insert(n, attrs);
                    }
                }
                map_response(ctx, "VerificationAttributes", Value::Object(found))
            }
            _ => OpOutput::json(self.run(ctx, name, body)?),
        })
    }
}
