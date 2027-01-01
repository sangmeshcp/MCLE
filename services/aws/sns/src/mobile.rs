//! Mobile push: platform applications and their device endpoints. Notifications are captured
//! for `/_mcle/mailbox` and never sent.

use crate::publish::{attributes, invalid};
use crate::Sns;
use mcle_sdk::{CloudError, Inspector, OpInput, RequestContext, SandboxId, Scope, Store};
use serde_json::{json, Map, Value};

const PAGE: usize = 100;

const PLATFORMS: [&str; 11] = [
    "ADM",
    "APNS",
    "APNS_SANDBOX",
    "APNS_VOIP",
    "APNS_VOIP_SANDBOX",
    "BAIDU",
    "GCM",
    "MACOS",
    "MACOS_SANDBOX",
    "MPNS",
    "WNS",
];

/// Application attributes that are accepted; the event ones name topics that are told of
/// endpoint changes.
const SETTINGS: [&str; 10] = [
    "PlatformCredential",
    "PlatformPrincipal",
    "ApplePlatformTeamID",
    "ApplePlatformBundleID",
    "Enabled",
    "EventEndpointCreated",
    "EventEndpointDeleted",
    "EventEndpointUpdated",
    "EventDeliveryFailure",
    "SuccessFeedbackSampleRate",
];
const SECRETS: [&str; 2] = ["PlatformCredential", "PlatformPrincipal"];

fn not_found(msg: &str) -> CloudError {
    CloudError::not_found(msg).with_code("NotFound")
}

fn parent(ctx: &RequestContext) -> String {
    match &ctx.scope {
        Scope::Aws { account, region } => format!("arn:aws:sns:{region}:{account}:"),
        _ => "arn:aws:sns:us-east-1:000000000000:".into(),
    }
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        v => v.to_string(),
    }
}

/// Records after `NextToken` (an ARN), one page of them.
fn page(
    input: &OpInput,
    mut all: Vec<(String, Value)>,
    member: &str,
    id: &str,
) -> Result<Value, CloudError> {
    let after = input.body_str("NextToken").unwrap_or_default();
    all.retain(|(arn, _)| arn.as_str() > after);
    all.sort_by(|a, b| a.0.cmp(&b.0));
    let next = (all.len() > PAGE).then(|| all[PAGE - 1].0.clone());
    let items: Vec<Value> = all
        .into_iter()
        .take(PAGE)
        .map(|(arn, record)| json!({id: arn, "Attributes": public(&record)}))
        .collect();
    let mut out = json!({ member: items });
    if let Some(n) = next {
        out["NextToken"] = json!(n);
    }
    Ok(out)
}

/// A record's attributes without its credentials.
fn public(record: &Value) -> Value {
    let mut a = record["Attributes"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    a.retain(|k, _| !SECRETS.contains(&k.as_str()));
    Value::Object(a)
}

impl Sns {
    fn applications(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), "sns-platform-applications")
    }

    fn endpoints(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), "sns-platform-endpoints")
    }

    fn pushes(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), "sns-pushes")
    }

    fn application(&self, ctx: &RequestContext, arn: &str) -> Result<Value, CloudError> {
        self.applications()
            .get(&ctx.sandbox, arn)
            .ok_or_else(|| not_found("PlatformApplication does not exist"))
    }

    pub(crate) fn endpoint(&self, ctx: &RequestContext, arn: &str) -> Result<Value, CloudError> {
        self.endpoints()
            .get(&ctx.sandbox, arn)
            .ok_or_else(|| not_found("Endpoint does not exist"))
    }

    /// Tells the application's event topic, if it has one, of a change to an endpoint.
    fn endpoint_event(&self, ctx: &RequestContext, app: &str, event: &str, endpoint: &str) {
        let Ok(record) = self.application(ctx, app) else {
            return;
        };
        let Some(topic) = record["Attributes"][format!("Event{event}")]
            .as_str()
            .filter(|t| !t.is_empty())
        else {
            return;
        };
        let message = json!({
            "EventType": event,
            "Resource": app,
            "Service": "SNS",
            "Time": self.timestamp(),
            "EndpointArn": endpoint,
        });
        // A topic that has gone is not told.
        let _ = self.publish(
            ctx,
            &json!({"TopicArn": topic, "Message": message.to_string()}),
        );
    }

    fn settings(&self, ctx: &RequestContext, sent: &Map<String, Value>) -> Result<(), CloudError> {
        for (k, v) in sent {
            if !SETTINGS.contains(&k.as_str()) {
                return Err(invalid(format!(
                    "Invalid parameter: Attributes Reason: {k} is not supported; MCLE writes no delivery status logs"
                )));
            }
            let topic = text(v);
            if k.starts_with("Event") && !topic.is_empty() {
                self.topic(ctx, &topic)?;
            }
        }
        Ok(())
    }

    pub(crate) fn mobile_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let sent = attributes(&input.body["Attributes"]);
        let app = input.body_str("PlatformApplicationArn").unwrap_or_default();
        let endpoint = input.body_str("EndpointArn").unwrap_or_default();
        Ok(match op {
            "CreatePlatformApplication" => {
                let name = input.body_str("Name").unwrap_or_default();
                let platform = input.body_str("Platform").unwrap_or_default();
                let valid = (1..=256).contains(&name.len())
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c));
                if !valid {
                    return Err(invalid("Invalid parameter: Name"));
                }
                if !PLATFORMS.contains(&platform) {
                    return Err(invalid("Invalid parameter: Platform"));
                }
                self.settings(ctx, &sent)?;
                if sent
                    .get("PlatformCredential")
                    .is_none_or(|v| text(v).is_empty())
                    && platform != "MPNS"
                {
                    return Err(invalid(
                        "Invalid parameter: Attributes Reason: PlatformCredential is required",
                    ));
                }
                let arn = format!("{}app/{platform}/{name}", parent(ctx));
                let mut all = sent.clone();
                all.entry("Enabled").or_insert(json!("true"));
                let record = json!({"Attributes": all});
                self.applications().put(&ctx.sandbox, &arn, &record)?;
                json!({ "PlatformApplicationArn": arn })
            }
            "GetPlatformApplicationAttributes" => {
                json!({"Attributes": public(&self.application(ctx, app)?)})
            }
            "SetPlatformApplicationAttributes" => {
                let mut record = self.application(ctx, app)?;
                self.settings(ctx, &sent)?;
                for (k, v) in sent {
                    record["Attributes"][k] = v;
                }
                self.applications().put(&ctx.sandbox, app, &record)?;
                json!({})
            }
            "DeletePlatformApplication" => {
                self.applications().delete(&ctx.sandbox, app);
                for (arn, _) in self.endpoints().list(&ctx.sandbox, "") {
                    if self.application_of(&arn) == app {
                        self.endpoints().delete(&ctx.sandbox, &arn);
                    }
                }
                json!({})
            }
            "ListPlatformApplications" => {
                let prefix = format!("{}app/", parent(ctx));
                let all = self.applications().list(&ctx.sandbox, &prefix);
                page(input, all, "PlatformApplications", "PlatformApplicationArn")?
            }
            "CreatePlatformEndpoint" => {
                self.application(ctx, app)?;
                let token = input.body_str("Token").unwrap_or_default();
                if token.is_empty() {
                    return Err(invalid("Invalid parameter: Token Reason: cannot be empty"));
                }
                let mut all = sent.clone();
                if all
                    .keys()
                    .any(|k| !["Enabled", "CustomUserData", "Token"].contains(&k.as_str()))
                {
                    return Err(invalid("Invalid parameter: Attributes"));
                }
                if let Some(data) = input.body_str("CustomUserData") {
                    all.insert("CustomUserData".into(), json!(data));
                }
                all.entry("Enabled").or_insert(json!("true"));
                all.insert("Token".into(), json!(token));
                let prefix = format!("{}/", app.replacen(":app/", ":endpoint/", 1));
                let twin = self
                    .endpoints()
                    .list(&ctx.sandbox, &prefix)
                    .into_iter()
                    .find(|(_, e)| e["Attributes"]["Token"] == token);
                if let Some((arn, e)) = twin {
                    if e["Attributes"] != Value::Object(all) {
                        return Err(invalid(format!(
                            "Invalid parameter: Token Reason: Endpoint {arn} already exists with the same Token, but different attributes."
                        )));
                    }
                    return Ok(json!({ "EndpointArn": arn }));
                }
                let arn = format!("{prefix}{}", self.host.ids.uuid());
                self.endpoints()
                    .put(&ctx.sandbox, &arn, &json!({"Attributes": all}))?;
                self.endpoint_event(ctx, app, "EndpointCreated", &arn);
                json!({ "EndpointArn": arn })
            }
            "GetEndpointAttributes" => {
                json!({"Attributes": public(&self.endpoint(ctx, endpoint)?)})
            }
            "SetEndpointAttributes" => {
                let mut record = self.endpoint(ctx, endpoint)?;
                for (k, v) in sent {
                    if !["Enabled", "CustomUserData", "Token"].contains(&k.as_str()) {
                        return Err(invalid("Invalid parameter: Attributes"));
                    }
                    record["Attributes"][k] = v;
                }
                self.endpoints().put(&ctx.sandbox, endpoint, &record)?;
                let app = self.application_of(endpoint);
                self.endpoint_event(ctx, &app, "EndpointUpdated", endpoint);
                json!({})
            }
            "DeleteEndpoint" => {
                if self.endpoints().delete(&ctx.sandbox, endpoint).is_some() {
                    let app = self.application_of(endpoint);
                    self.endpoint_event(ctx, &app, "EndpointDeleted", endpoint);
                }
                json!({})
            }
            "ListEndpointsByPlatformApplication" => {
                self.application(ctx, app)?;
                let prefix = format!("{}/", app.replacen(":app/", ":endpoint/", 1));
                let all = self.endpoints().list(&ctx.sandbox, &prefix);
                page(input, all, "Endpoints", "EndpointArn")?
            }
            _ => return Err(CloudError::not_implemented("sns", op)),
        })
    }

    fn application_of(&self, endpoint: &str) -> String {
        endpoint
            .rsplit_once('/')
            .map_or(endpoint, |(app, _)| app)
            .replacen(":endpoint/", ":app/", 1)
    }

    /// Whether a notification could be captured for `endpoint`.
    fn deliverable(&self, ctx: &RequestContext, endpoint: &str) -> Result<Value, CloudError> {
        let record = self.endpoint(ctx, endpoint)?;
        let app = self.application(ctx, &self.application_of(endpoint))?;
        if text(&app["Attributes"]["Enabled"]) == "false" {
            return Err(CloudError::invalid("Platform application is disabled")
                .with_code("PlatformApplicationDisabled"));
        }
        if text(&record["Attributes"]["Enabled"]) == "false" {
            return Err(CloudError::invalid("Endpoint is disabled").with_code("EndpointDisabled"));
        }
        Ok(record)
    }

    /// Captures one notification to a device. `messages` is the parsed body of a
    /// `MessageStructure: json` publish, whose member for the platform wins over `default`.
    pub(crate) fn push(
        &self,
        ctx: &RequestContext,
        endpoint: &str,
        message: &str,
        messages: Option<&Map<String, Value>>,
        attrs: &Map<String, Value>,
        id: &str,
    ) -> Result<(), CloudError> {
        let record = self.deliverable(ctx, endpoint)?;
        let platform = endpoint
            .split(":endpoint/")
            .nth(1)
            .and_then(|p| p.split('/').next())
            .unwrap_or_default();
        let message = messages
            .and_then(|m| m.get(platform).or_else(|| m.get("default")))
            .and_then(Value::as_str)
            .unwrap_or(message);
        // A mailbox row, shaped as the mail engine's are.
        let capture = json!({
            "id": id,
            "cloud": "aws",
            "service": "sns",
            "channel": "push",
            "to": [record["Attributes"]["Token"]],
            "text": message,
            "endpoint_arn": endpoint,
            "platform": platform,
            "attributes": attrs,
            "created": self.timestamp(),
        });
        self.pushes().put(
            &ctx.sandbox,
            &format!("{}/{id}/{endpoint}", self.timestamp()),
            &capture,
        )?;
        Ok(())
    }
}

/// Text messages and mobile notifications both show in `/_mcle/mailbox`.
impl Inspector for Sns {
    fn mailbox(&self, sandbox: &SandboxId, clear: bool) -> Vec<Value> {
        let mut rows = self.mail.mailbox(sandbox, clear);
        let store = self.pushes();
        let mut pushes = store.list(sandbox, "");
        pushes.sort_by(|a, b| a.0.cmp(&b.0));
        for (key, row) in pushes {
            if clear {
                store.delete(sandbox, &key);
            }
            rows.push(row);
        }
        rows
    }
}
