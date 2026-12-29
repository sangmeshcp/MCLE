#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod extra;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mcle_cloud_aws::ses::{
    self, config_set_missing, exists, invalid, message_tags, not_found, reject, strings,
    unsupported, Api, ConfigSet, Destination, SendRequest, Ses,
};
use mcle_engine_mail::{address, Attachment, Identity, Outbound, Template};
use mcle_sdk::util::percent_decode;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, Inspector, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const API: Api = Api::V2;

const EVENT_TYPES: [&str; 7] = [
    "SEND",
    "REJECT",
    "BOUNCE",
    "COMPLAINT",
    "DELIVERY",
    "RENDERING_FAILURE",
    "DELIVERY_DELAY",
];

/// The SES v2 REST API on the mail engine.
pub struct SesV2 {
    ses: Ses,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(SesV2 {
        ses: Ses::new(host),
    })
}

fn label(input: &OpInput, name: &str) -> String {
    percent_decode(input.param(name).unwrap_or_default())
}

fn required<'a>(v: &'a Value, what: &str) -> Result<&'a str, CloudError> {
    v.as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(API, format!("{what} is required.")))
}

fn opt(v: &Value) -> Option<String> {
    v.as_str().map(str::to_string)
}

fn kind(i: &Identity) -> &str {
    i.attributes["type"].as_str().unwrap_or("EMAIL_ADDRESS")
}

fn tags(i: &Identity) -> Vec<Value> {
    i.attributes["tags"].as_array().cloned().unwrap_or_default()
}

fn mail_from(i: &Identity) -> Value {
    let from = &i.attributes["mailFrom"];
    let behavior = match from["behavior"].as_str() {
        Some("RejectMessage") => "REJECT_MESSAGE",
        _ => "USE_DEFAULT_VALUE",
    };
    match from["domain"].as_str() {
        Some(d) => {
            json!({"MailFromDomain": d, "MailFromDomainStatus": "SUCCESS", "BehaviorOnMxFailure": behavior})
        }
        None => json!({"BehaviorOnMxFailure": behavior}),
    }
}

fn headers_of(v: &Value) -> Vec<(String, String)> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|h| {
            (
                opt(&h["Name"]).unwrap_or_default(),
                opt(&h["Value"]).unwrap_or_default(),
            )
        })
        .collect()
}

fn attachments_of(v: &Value) -> Result<Vec<Attachment>, CloudError> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|a| {
            let name = required(&a["FileName"], "Attachments.FileName")?;
            address::check_field("a file name", name).map_err(|e| invalid(API, e.to_string()))?;
            let content = B64
                .decode(required(&a["RawContent"], "Attachments.RawContent")?)
                .map_err(|_| invalid(API, "Attachments.RawContent is not base64."))?;
            Ok(Attachment {
                filename: Some(name.to_string()),
                content_type: opt(&a["ContentType"])
                    .unwrap_or_else(|| "application/octet-stream".into()),
                content,
            })
        })
        .collect()
}

fn template_of(name: &str, content: &Value) -> Template {
    Template {
        name: name.to_string(),
        subject: opt(&content["Subject"]).unwrap_or_default(),
        text: opt(&content["Text"]).unwrap_or_default(),
        html: opt(&content["Html"]).unwrap_or_default(),
        attributes: Value::Null,
    }
}

fn template_content(t: &Template) -> Value {
    let mut out = json!({"Subject": t.subject});
    for (k, v) in [("Text", &t.text), ("Html", &t.html)] {
        if !v.is_empty() {
            out[k] = v.clone().into();
        }
    }
    out
}

fn destination_of(v: &Value, mut d: Destination) -> Result<Destination, CloudError> {
    reject(
        v,
        &[
            "CloudWatchDestination",
            "KinesisFirehoseDestination",
            "PinpointDestination",
        ],
    )?;
    if let Some(on) = v["Enabled"].as_bool() {
        d.enabled = on;
    }
    if !v["MatchingEventTypes"].is_null() {
        d.types = strings(&v["MatchingEventTypes"]);
    }
    if let Some(t) = d.types.iter().find(|t| !EVENT_TYPES.contains(&t.as_str())) {
        return Err(unsupported(&format!("event type {t}")));
    }
    if let Some(arn) = v["SnsDestination"]["TopicArn"].as_str() {
        d.sns_topic = Some(arn.to_string());
        d.event_bus = None;
    }
    if let Some(arn) = v["EventBridgeDestination"]["EventBusArn"].as_str() {
        d.event_bus = Some(arn.to_string());
        d.sns_topic = None;
    }
    if d.types.is_empty() || (d.sns_topic.is_none() && d.event_bus.is_none()) {
        return Err(invalid(
            API,
            "An event destination needs MatchingEventTypes and an SNS or EventBridge destination.",
        ));
    }
    Ok(d)
}

fn destination_json(name: &str, d: &Destination) -> Value {
    let mut out = json!({"Name": name, "Enabled": d.enabled, "MatchingEventTypes": d.types});
    if let Some(arn) = &d.sns_topic {
        out["SnsDestination"] = json!({ "TopicArn": arn });
    }
    if let Some(arn) = &d.event_bus {
        out["EventBridgeDestination"] = json!({ "EventBusArn": arn });
    }
    out
}

impl SesV2 {
    fn identity(&self, ctx: &RequestContext, name: &str) -> Result<Identity, CloudError> {
        self.ses
            .mail
            .identity(&ctx.sandbox, &ctx.scope, name)
            .ok_or_else(|| not_found(API, "", format!("Email identity <{name}> does not exist.")))
    }

    fn set(&self, ctx: &RequestContext, input: &OpInput) -> Result<ConfigSet, CloudError> {
        let name = label(input, "ConfigurationSetName");
        self.ses
            .config_set(ctx, &name)
            .ok_or_else(|| config_set_missing(API, &name))
    }

    fn identity_output(i: &Identity) -> Value {
        let dkim = if kind(i) == "DOMAIN" {
            let token = i.attributes["token"].as_str().unwrap_or_default();
            let tokens: Vec<String> = (0..3)
                .map(|n| format!("{}{n}", token.chars().take(31).collect::<String>()))
                .collect();
            json!({"SigningEnabled": i.attributes["dkimDisabled"] != true, "Status": "SUCCESS", "Tokens": tokens,
                   "SigningAttributesOrigin": "AWS_SES"})
        } else {
            json!({"SigningEnabled": false, "Status": "NOT_STARTED"})
        };
        let mut out = json!({
            "IdentityType": kind(i),
            "VerifiedForSendingStatus": i.verified,
            "VerificationStatus": "SUCCESS",
            "FeedbackForwardingStatus": i.attributes["forwardingDisabled"] != true,
            "DkimAttributes": dkim,
            "MailFromAttributes": mail_from(i),
            "Tags": tags(i),
        });
        if let Some(set) = i.attributes["configurationSet"].as_str() {
            out["ConfigurationSetName"] = set.into();
        }
        out
    }

    fn send(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        reject(
            body,
            &[
                "FromEmailAddressIdentityArn",
                "FeedbackForwardingEmailAddress",
                "FeedbackForwardingEmailAddressIdentityArn",
                "ListManagementOptions",
                "EndpointId",
                "TenantName",
            ],
        )?;
        let destination = &body["Destination"];
        let from = opt(&body["FromEmailAddress"]);
        let content = &body["Content"];
        let config_set = opt(&body["ConfigurationSetName"]).or_else(|| {
            let address = address::mailbox_of(from.as_deref()?);
            let identity = self.ses.mail.sender(&ctx.sandbox, &ctx.scope, address)?;
            opt(&identity.attributes["configurationSet"])
        });
        let mut request = SendRequest {
            source: from.clone(),
            message: Outbound {
                from: from.clone().unwrap_or_default(),
                to: strings(&destination["ToAddresses"]),
                cc: strings(&destination["CcAddresses"]),
                bcc: strings(&destination["BccAddresses"]),
                reply_to: strings(&body["ReplyToAddresses"]),
                tags: message_tags(API, &body["EmailTags"])?,
                ..Outbound::default()
            },
            config_set,
            ..SendRequest::default()
        };
        match (&content["Simple"], &content["Raw"], &content["Template"]) {
            (simple, Value::Null, Value::Null) if !simple.is_null() => {
                required(&body["FromEmailAddress"], "FromEmailAddress")?;
                request.message.subject =
                    Some(required(&simple["Subject"]["Data"], "Subject")?.to_string());
                request.message.text = opt(&simple["Body"]["Text"]["Data"]);
                request.message.html = opt(&simple["Body"]["Html"]["Data"]);
                request.message.headers = headers_of(&simple["Headers"]);
                request.message.attachments = attachments_of(&simple["Attachments"])?;
            }
            (Value::Null, raw, Value::Null) if !raw.is_null() => {
                let data = required(&raw["Data"], "Content.Raw.Data")?;
                request.raw = Some(
                    B64.decode(data)
                        .map_err(|_| invalid(API, "Content.Raw.Data is not base64."))?,
                );
            }
            (Value::Null, Value::Null, t) if !t.is_null() => {
                required(&body["FromEmailAddress"], "FromEmailAddress")?;
                reject(t, &["TemplateArn"])?;
                let template = if t["TemplateContent"].is_null() {
                    let name = required(&t["TemplateName"], "TemplateName")?;
                    self.ses.template(API, ctx, name)?
                } else {
                    let inline = template_of("inline", &t["TemplateContent"]);
                    inline
                        .check()
                        .map_err(|e| ses::map_error(API, &ctx.scope, e))?;
                    inline
                };
                let data = self.ses.template_data(API, t["TemplateData"].as_str())?;
                request.message.headers = headers_of(&t["Headers"]);
                request.message.attachments = attachments_of(&t["Attachments"])?;
                self.ses
                    .apply_template(API, ctx, &template, &data, &mut request)?;
            }
            _ => {
                return Err(invalid(
                    API,
                    "Content must have exactly one of Simple, Raw and Template.",
                ))
            }
        }
        Ok(json!({ "MessageId": self.ses.send(API, ctx, request)? }))
    }

    fn suppressed(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let address = label(input, "EmailAddress");
        self.ses
            .mail
            .suppression(&ctx.sandbox, &ctx.scope, &address)
            .ok_or_else(|| {
                not_found(
                    API,
                    "",
                    format!("Email address {address} does not exist on your suppression list."),
                )
            })
    }

    /// The identity or configuration set an ARN names, for the tag operations.
    fn tagged(&self, ctx: &RequestContext, arn: &str) -> Result<Vec<Value>, CloudError> {
        if mcle_cloud_aws::foreign_arn(&ctx.scope, arn) {
            return Err(invalid(API, format!("Unsupported resource ARN <{arn}>.")));
        }
        if let Some((_, name)) = arn.split_once(":identity/") {
            return Ok(tags(&self.identity(ctx, name)?));
        }
        if let Some(found) = self.booked(ctx, arn) {
            return Ok(found?.1["Tags"].as_array().cloned().unwrap_or_default());
        }
        let name = arn
            .split_once(":configuration-set/")
            .map(|(_, n)| n)
            .ok_or_else(|| invalid(API, format!("Unsupported resource ARN <{arn}>.")))?;
        self.ses
            .config_set(ctx, name)
            .map(|s| s.tags)
            .ok_or_else(|| config_set_missing(API, name))
    }

    fn retag(&self, ctx: &RequestContext, arn: &str, new: Vec<Value>) -> Result<(), CloudError> {
        if let Some(found) = self.booked(ctx, arn) {
            let (key, mut record) = found?;
            record["Tags"] = new.into();
            return self.write(ctx, &key, &record);
        }
        if let Some((_, name)) = arn.split_once(":identity/") {
            let mut identity = self.identity(ctx, name)?;
            identity.attributes["tags"] = new.into();
            self.ses
                .mail
                .put_identity(&ctx.sandbox, &ctx.scope, &identity);
        } else if let Some((_, name)) = arn.split_once(":configuration-set/") {
            if let Some(mut set) = self.ses.config_set(ctx, name) {
                set.tags = new;
                self.ses.put_config_set(ctx, &set)?;
            }
        }
        Ok(())
    }

    fn run(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let ses = &self.ses;
        let (sb, scope, body) = (&ctx.sandbox, &ctx.scope, &input.body);
        if let Some(done) = self.extra(ctx, op, input) {
            return done;
        }
        Ok(match op {
            "CreateEmailIdentity" => {
                reject(body, &["DkimSigningAttributes"])?;
                let name = required(&body["EmailIdentity"], "EmailIdentity")?;
                ses.check_identity_name(API, name)?;
                if ses.mail.identity(sb, scope, name).is_some() {
                    return Err(exists(
                        API,
                        format!("Email identity {name} already exists."),
                    ));
                }
                let mut identity = ses.verify(
                    ctx,
                    name,
                    body["Tags"].as_array().cloned().unwrap_or_default(),
                );
                if let Some(set) = body["ConfigurationSetName"].as_str() {
                    ses.config_set(ctx, set)
                        .ok_or_else(|| config_set_missing(API, set))?;
                    identity.attributes["configurationSet"] = set.into();
                    ses.mail.put_identity(sb, scope, &identity);
                }
                let out = Self::identity_output(&identity);
                json!({"IdentityType": out["IdentityType"],
                       "VerifiedForSendingStatus": true,
                       "DkimAttributes": out["DkimAttributes"]})
            }
            "GetEmailIdentity" => {
                let i = self.identity(ctx, &label(input, "EmailIdentity"))?;
                Self::identity_output(&i)
            }
            "DeleteEmailIdentity" => {
                let name = label(input, "EmailIdentity");
                self.identity(ctx, &name)?;
                ses.mail.delete_identity(sb, scope, &name);
                json!({})
            }
            "ListEmailIdentities" | "ListEmailIdentitiesGet" => {
                let items: Vec<Value> = ses
                    .mail
                    .identities(sb, scope)
                    .iter()
                    .map(|i| {
                        json!({"IdentityType": kind(i), "IdentityName": i.name,
                               "SendingEnabled": i.verified, "VerificationStatus": "SUCCESS"})
                    })
                    .collect();
                json!({ "EmailIdentities": items })
            }
            "GetAccount" => json!({
                "ProductionAccessEnabled": true,
                "SendingEnabled": true,
                "EnforcementStatus": "HEALTHY",
                "DedicatedIpAutoWarmupEnabled": false,
                "SendQuota": {"Max24HourSend": 50000.0, "MaxSendRate": 100.0,
                              "SentLast24Hours": 0.0},
                "SuppressionAttributes": {"SuppressedReasons": ["BOUNCE", "COMPLAINT"]},
            }),
            "SendEmail" => self.send(ctx, body)?,
            "CreateEmailTemplate" | "UpdateEmailTemplate" => {
                let create = op == "CreateEmailTemplate";
                let name = if create {
                    required(&body["TemplateName"], "TemplateName")?.to_string()
                } else {
                    label(input, "TemplateName")
                };
                let template = template_of(&name, &body["TemplateContent"]);
                ses.put_template(API, ctx, template, create)?;
                json!({})
            }
            "GetEmailTemplate" => {
                let t = ses.template(API, ctx, &label(input, "TemplateName"))?;
                json!({"TemplateName": t.name, "TemplateContent": template_content(&t)})
            }
            "DeleteEmailTemplate" => {
                let name = label(input, "TemplateName");
                if !ses.mail.delete_template(sb, scope, &name) {
                    return Err(ses::template_missing(API, &name));
                }
                json!({})
            }
            "ListEmailTemplates" => {
                let items: Vec<Value> = ses
                    .mail
                    .templates(sb, scope)
                    .into_iter()
                    .map(|t| json!({ "TemplateName": t.name }))
                    .collect();
                json!({ "TemplatesMetadata": items })
            }
            "TestRenderEmailTemplate" => {
                let t = ses.template(API, ctx, &label(input, "TemplateName"))?;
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
            "PutSuppressedDestination" => {
                let address = required(&body["EmailAddress"], "EmailAddress")?;
                address::check_address(address).map_err(|e| ses::map_error(API, scope, e))?;
                let reason = required(&body["Reason"], "Reason")?;
                if !matches!(reason, "BOUNCE" | "COMPLAINT") {
                    return Err(invalid(API, "Reason must be BOUNCE or COMPLAINT."));
                }
                let record = json!({"EmailAddress": address, "Reason": reason,
                                    "LastUpdateTime": self.epoch()});
                ses.mail.suppress(sb, scope, address, &record);
                json!({})
            }
            "GetSuppressedDestination" => {
                json!({ "SuppressedDestination": self.suppressed(ctx, input)? })
            }
            "DeleteSuppressedDestination" => {
                self.suppressed(ctx, input)?;
                ses.mail
                    .unsuppress(sb, scope, &label(input, "EmailAddress"));
                json!({})
            }
            "ListSuppressedDestinations" => {
                let reason = input.query("Reason");
                let items: Vec<Value> = ses
                    .mail
                    .suppressions(sb, scope)
                    .into_iter()
                    .filter(|s| reason.is_none_or(|r| s["Reason"] == r))
                    .collect();
                json!({ "SuppressedDestinationSummaries": items })
            }
            "CreateConfigurationSet" => {
                reject(
                    body,
                    &[
                        "TrackingOptions",
                        "DeliveryOptions",
                        "ReputationOptions",
                        "SuppressionOptions",
                        "VdmOptions",
                        "ArchivingOptions",
                    ],
                )?;
                let name = required(&body["ConfigurationSetName"], "ConfigurationSetName")?;
                let legal = name.len() <= 64
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
                if !legal {
                    return Err(invalid(
                        API,
                        format!("Invalid configuration set name <{name}>."),
                    ));
                }
                if ses.config_set(ctx, name).is_some() {
                    return Err(exists(
                        API,
                        format!("Configuration set {name} already exists."),
                    ));
                }
                ses.put_config_set(
                    ctx,
                    &ConfigSet {
                        name: name.to_string(),
                        sending_disabled: body["SendingOptions"]["SendingEnabled"] == false,
                        tags: body["Tags"].as_array().cloned().unwrap_or_default(),
                        ..ConfigSet::default()
                    },
                )?;
                json!({})
            }
            "GetConfigurationSet" => {
                let set = self.set(ctx, input)?;
                json!({"ConfigurationSetName": set.name, "Tags": set.tags,
                       "SendingOptions": {"SendingEnabled": !set.sending_disabled}})
            }
            "ListConfigurationSets" | "ListConfigurationSetsGet" => {
                let names: Vec<String> = ses.config_sets(ctx).into_iter().map(|s| s.name).collect();
                json!({ "ConfigurationSets": names })
            }
            "DeleteConfigurationSet" => {
                let set = self.set(ctx, input)?;
                ses.delete_config_set(ctx, &set.name);
                json!({})
            }
            "CreateConfigurationSetEventDestination" => {
                let mut set = self.set(ctx, input)?;
                let name = required(&body["EventDestinationName"], "EventDestinationName")?;
                if set.destinations.contains_key(name) {
                    return Err(exists(
                        API,
                        format!("Event destination {name} already exists."),
                    ));
                }
                let d = destination_of(&body["EventDestination"], Destination::default())?;
                set.destinations.insert(name.to_string(), d);
                ses.put_config_set(ctx, &set)?;
                json!({})
            }
            "UpdateConfigurationSetEventDestination" | "DeleteConfigurationSetEventDestination" => {
                let mut set = self.set(ctx, input)?;
                let name = label(input, "EventDestinationName");
                let old = set.destinations.remove(&name).ok_or_else(|| {
                    not_found(
                        API,
                        "",
                        format!("Event destination <{name}> does not exist."),
                    )
                })?;
                if op.starts_with("Update") {
                    let d = destination_of(&body["EventDestination"], old)?;
                    set.destinations.insert(name, d);
                }
                ses.put_config_set(ctx, &set)?;
                json!({})
            }
            "GetConfigurationSetEventDestinations" => {
                let set = self.set(ctx, input)?;
                let items: Vec<Value> = set
                    .destinations
                    .iter()
                    .map(|(n, d)| destination_json(n, d))
                    .collect();
                json!({ "EventDestinations": items })
            }
            "ListTagsForResource" => {
                let arn = percent_decode(input.query("ResourceArn").unwrap_or_default());
                json!({ "Tags": self.tagged(ctx, &arn)? })
            }
            "TagResource" => {
                let arn = required(&body["ResourceArn"], "ResourceArn")?;
                let mut all = self.tagged(ctx, arn)?;
                for tag in body["Tags"].as_array().cloned().unwrap_or_default() {
                    all.retain(|t| t["Key"] != tag["Key"]);
                    all.push(tag);
                }
                self.retag(ctx, arn, all)?;
                json!({})
            }
            "UntagResource" => {
                let arn = percent_decode(input.query("ResourceArn").unwrap_or_default());
                let keys: Vec<String> = input
                    .query
                    .iter()
                    .filter(|(k, _)| k == "TagKeys")
                    .map(|(_, v)| percent_decode(v))
                    .collect();
                let mut all = self.tagged(ctx, &arn)?;
                all.retain(|t| !keys.iter().any(|k| t["Key"] == k.as_str()));
                self.retag(ctx, &arn, all)?;
                json!({})
            }
            _ => return Err(CloudError::not_implemented("sesv2", op)),
        })
    }

    fn epoch(&self) -> f64 {
        self.ses.host.clock.now().unix_timestamp() as f64
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for SesV2 {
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
        self.run(ctx, self.op_meta(op).name, &input)
            .map(OpOutput::json)
    }
}
