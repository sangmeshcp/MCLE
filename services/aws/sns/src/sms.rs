//! Text messages: captured by the mail engine, never sent.

use crate::Sns;
use mcle_cloud_aws::{query, xml};
use mcle_engine_mail::{Channel, Limits, MailError, Outbound, Outcome};
use mcle_sdk::{CloudError, CloudId, OpOutput, RequestContext, Scope};
use serde_json::{json, Map, Value};

/// The most text one SMS publish may hold.
const MAX_CHARS: usize = 1600;

const LIMITS: Limits = Limits {
    bytes: 16 * 1024,
    recipients: 1,
};

/// Stored attributes that change nothing MCLE would have to emulate.
const STORED: [&str; 3] = ["MonthlySpendLimit", "DefaultSenderID", "DefaultSMSType"];
/// Attributes that ask for delivery logs or reports, which are not written.
const UNSUPPORTED: [&str; 3] = [
    "DeliveryStatusIAMRole",
    "DeliveryStatusSuccessSamplingRate",
    "UsageReportS3Bucket",
];

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg).with_code("InvalidParameter")
}

/// E.164: `+`, a non-zero digit, at most fifteen digits.
pub(crate) fn phone_number(v: &Value) -> Result<&str, CloudError> {
    let number = v.as_str().unwrap_or_default();
    let digits = number.strip_prefix('+').unwrap_or_default();
    let valid = (2..=15).contains(&digits.len())
        && !digits.starts_with('0')
        && digits.bytes().all(|b| b.is_ascii_digit());
    if valid {
        Ok(number)
    } else {
        Err(invalid(format!(
            "Invalid parameter: PhoneNumber Reason: {number} is not a valid phone number"
        )))
    }
}

/// Opt-outs belong to an account in a region, apart from SES's suppressed addresses.
fn scope(ctx: &RequestContext) -> Scope {
    let (account, region) = match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    };
    Scope::Ext {
        cloud: CloudId::AWS,
        parts: vec!["sms".into(), account, region],
    }
}

impl Sns {
    fn sms_attributes(&self, ctx: &RequestContext) -> Map<String, Value> {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.as_str(), region.as_str()),
            _ => ("000000000000", "us-east-1"),
        };
        self.sms
            .get(&ctx.sandbox, &format!("{account}/{region}"))
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    }

    /// Captures one text message and returns its id.
    pub(crate) fn text(
        &self,
        ctx: &RequestContext,
        number: &str,
        message: &str,
        attributes: &Map<String, Value>,
        id: String,
    ) -> Result<(), CloudError> {
        if message.is_empty() {
            return Err(invalid("Invalid parameter: Empty message"));
        }
        if message.chars().count() > MAX_CHARS {
            return Err(invalid("Invalid parameter: Message too long"));
        }
        let from = attributes
            .get("AWS.SNS.SMS.SenderID")
            .and_then(|a| a["StringValue"].as_str())
            .map(str::to_string)
            .or_else(|| {
                self.sms_attributes(ctx)
                    .get("DefaultSenderID")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default();
        let tags = attributes
            .iter()
            .filter_map(|(k, a)| Some((k.clone(), a["StringValue"].as_str()?.to_string())))
            .collect();
        let outbound = Outbound {
            channel: Channel::Sms,
            from,
            to: vec![number.to_string()],
            text: Some(message.to_string()),
            tags,
            ..Outbound::default()
        };
        self.mail
            .send(
                &ctx.sandbox,
                &scope(ctx),
                "sns",
                id,
                outbound,
                LIMITS,
                &|_| Outcome::Delivered,
            )
            .map(|_| ())
            .map_err(|e| match e {
                MailError::RateExceeded => {
                    CloudError::throttled("Rate exceeded").with_code("Throttled")
                }
                e => invalid(format!("Invalid parameter: {e}")),
            })
    }

    pub(crate) fn sms_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.as_str(), region.as_str()),
            _ => ("000000000000", "us-east-1"),
        };
        match op {
            "SetSMSAttributes" => {
                let new = crate::publish::attributes(&body["attributes"]);
                if new.is_empty() {
                    return Err(invalid("Invalid parameter: attributes is required"));
                }
                let mut stored = self.sms_attributes(ctx);
                for (name, value) in new {
                    let value = value.as_str().unwrap_or_default().to_string();
                    if UNSUPPORTED.contains(&name.as_str()) && !value.is_empty() {
                        return Err(CloudError::not_implemented("sns", &name));
                    }
                    // An empty value removes the setting, as Terraform's destroy does.
                    if value.is_empty()
                        && (STORED.contains(&name.as_str()) || UNSUPPORTED.contains(&name.as_str()))
                    {
                        stored.remove(&name);
                        continue;
                    }
                    let ok = match name.as_str() {
                        "DefaultSMSType" => {
                            matches!(value.as_str(), "Promotional" | "Transactional")
                        }
                        "MonthlySpendLimit" => value.parse::<u64>().is_ok(),
                        n => STORED.contains(&n),
                    };
                    if !ok {
                        return Err(invalid(format!("Invalid parameter: {name}")));
                    }
                    stored.insert(name, value.into());
                }
                let _ = self.sms.put(
                    &ctx.sandbox,
                    &format!("{account}/{region}"),
                    &Value::Object(stored),
                );
                Ok(OpOutput::json(json!({})))
            }
            "GetSMSAttributes" => {
                let wanted: Vec<&str> = body["attributes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                let mut found = self.sms_attributes(ctx);
                found.retain(|k, _| wanted.is_empty() || wanted.contains(&k.as_str()));
                let style = xml::Style {
                    default_item: "member",
                    hint: &|k| (k == "xml.map.attributes").then_some("true"),
                    rename: xml::same,
                    wire: false,
                };
                Ok(query::render_with(
                    op,
                    "",
                    &ctx.request_id,
                    &json!({ "attributes": found }),
                    &style,
                ))
            }
            // No number opts out by itself.
            "ListPhoneNumbersOptedOut" => Ok(OpOutput::json(json!({ "phoneNumbers": [] }))),
            "CheckIfPhoneNumberIsOptedOut" => {
                let number = phone_number(&body["phoneNumber"])?;
                let out = self
                    .mail
                    .suppression(&ctx.sandbox, &scope(ctx), number)
                    .is_some();
                Ok(OpOutput::json(json!({ "isOptedOut": out })))
            }
            _ => {
                let number = phone_number(&body["phoneNumber"])?;
                self.mail.unsuppress(&ctx.sandbox, &scope(ctx), number);
                Ok(OpOutput::json(json!({})))
            }
        }
    }
}
