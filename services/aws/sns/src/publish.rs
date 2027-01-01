use crate::Sns;
use mcle_engine_pubsub::{filter, Push, Retry};
use mcle_engine_queue::NewMessage;
use mcle_sdk::crud::CrudRecord;
use mcle_sdk::{Body, CloudError, OpInput, OpOutput, RequestContext, Scope};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use time::format_description::well_known::Rfc3339;

const SUBSCRIPTION: &str = "subscription";

fn scope(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

pub(crate) fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg).with_code("InvalidParameter")
}

fn not_found(msg: impl Into<String>) -> CloudError {
    CloudError::not_found(msg).with_code("NotFound")
}

/// `{account, region, name}` of an ARN in `service`.
fn parse_arn(arn: &str, service: &str) -> Option<(String, String, String)> {
    let p: Vec<&str> = arn.split(':').collect();
    (p.len() >= 6 && p[2] == service).then(|| (p[4].into(), p[3].into(), p[5].into()))
}

/// Tags as `{Key, Value}` items, from a list or a plain map.
pub(crate) fn tag_list(v: &Value) -> Vec<Value> {
    match v {
        Value::Array(items) => items.clone(),
        Value::Object(m) => m
            .iter()
            .map(|(k, v)| json!({"Key": k, "Value": v}))
            .collect(),
        _ => Vec::new(),
    }
}

fn truthy(v: &Value) -> bool {
    matches!(v, Value::Bool(true)) || v.as_str() == Some("true")
}

/// Message attributes as a map, from JSON or the query protocol's `entry.N.Name/Value` list.
pub(crate) fn attributes(v: &Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|i| Some((i["Name"].as_str()?.to_string(), i["Value"].clone())))
            .collect(),
        _ => Map::new(),
    }
}

/// The attribute document filter policies see: numbers as numbers, string arrays as arrays.
fn filter_doc(attrs: &Map<String, Value>) -> Value {
    let mut doc = Map::new();
    for (k, a) in attrs {
        let ty = a["DataType"].as_str().unwrap_or_default();
        let s = a["StringValue"].as_str();
        let v = if ty.starts_with("Number") {
            s.and_then(|s| s.parse::<f64>().ok()).map(|n| json!(n))
        } else if ty == "String.Array" {
            s.and_then(|s| serde_json::from_str::<Value>(s).ok())
        } else if ty.starts_with("String") {
            s.map(|s| json!(s))
        } else {
            None
        };
        if let Some(v) = v {
            doc.insert(k.clone(), v);
        }
    }
    Value::Object(doc)
}

/// A top-level field of an answer, JSON or already rendered as query XML.
fn output_field(out: &OpOutput, name: &str) -> Option<String> {
    match &out.body {
        Body::Json(v) => v[name].as_str().map(str::to_string),
        Body::Text { data, .. } => {
            let open = format!("<{name}>");
            let start = data.find(&open)? + open.len();
            let end = data[start..].find(&format!("</{name}>"))?;
            Some(data[start..start + end].to_string())
        }
        _ => None,
    }
}

fn set_output_field(out: &mut OpOutput, name: &str, old: &str, new: &str) {
    match &mut out.body {
        Body::Json(v) => v[name] = json!(new),
        Body::Text { data, .. } => {
            *data = data.replace(
                &format!("<{name}>{old}</{name}>"),
                &format!("<{name}>{new}</{name}>"),
            );
        }
        _ => {}
    }
}

/// A subscription's ARN: its topic's ARN and its id.
fn sub_arn(r: &CrudRecord) -> String {
    match r.body["SubscriptionArn"].as_str() {
        Some(a) if !a.is_empty() => a.to_string(),
        _ => format!(
            "{}:{}",
            r.body["TopicArn"].as_str().unwrap_or_default(),
            r.name
        ),
    }
}

fn check_policy(policy: &str) -> Result<(), CloudError> {
    let v: Value = serde_json::from_str(policy).map_err(|e| {
        invalid(format!(
            "Invalid parameter: FilterPolicy: failed to parse JSON. {e}"
        ))
    })?;
    filter::validate(&v).map_err(|e| invalid(format!("Invalid parameter: FilterPolicy: {}", e.0)))
}

impl Sns {
    pub(crate) fn subscriptions(&self, ctx: &RequestContext) -> Vec<CrudRecord> {
        self.generic.engine().list(&ctx.sandbox, SUBSCRIPTION, "")
    }

    pub(crate) fn topic(&self, ctx: &RequestContext, arn: &str) -> Result<CrudRecord, CloudError> {
        let (account, region, name) =
            parse_arn(arn, "sns").ok_or_else(|| not_found("Topic does not exist"))?;
        self.generic
            .engine()
            .get(&ctx.sandbox, "topic", &format!("{account}/{region}/{name}"))
            .ok_or_else(|| not_found("Topic does not exist"))
    }

    fn tagged_topic(&self, ctx: &RequestContext, body: &Value) -> Result<CrudRecord, CloudError> {
        self.topic(ctx, body["ResourceArn"].as_str().unwrap_or_default())
            .map_err(|_| {
                CloudError::not_found("Resource does not exist").with_code("ResourceNotFound")
            })
    }

    fn permission(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<(), CloudError> {
        let arn = b["TopicArn"].as_str().unwrap_or_default();
        let rec = self.topic(ctx, arn)?;
        let label = b["Label"].as_str().unwrap_or_default();
        let list = |k: &str| -> Vec<&str> {
            b[k].as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect()
        };
        let mut body = rec.body.clone();
        let policy = body["Attributes"]["Policy"].as_str();
        let changed = if op == "AddPermission" {
            let (accounts, actions) = (list("AWSAccountId"), list("ActionName"));
            if label.is_empty() || accounts.is_empty() || actions.is_empty() {
                return Err(invalid(
                    "Invalid parameter: Label, AWSAccountId and ActionName are required",
                ));
            }
            mcle_cloud_aws::permission::add(policy, "sns", arn, label, &accounts, &actions)
                .ok_or_else(|| invalid("Invalid parameter: Statement already exists"))?
        } else {
            match mcle_cloud_aws::permission::remove(policy, label) {
                Some(p) => p,
                None => return Ok(()),
            }
        };
        body["Attributes"]["Policy"] = json!(changed);
        self.generic.engine().replace(&ctx.sandbox, rec, body)?;
        Ok(())
    }

    fn base(&self, ctx: &RequestContext) -> String {
        ctx.public_base_url.trim_end_matches('/').to_string()
    }

    pub(crate) fn before_crud(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<(), CloudError> {
        match op {
            "Subscribe" => {
                self.topic(ctx, input.body_str("TopicArn").unwrap_or_default())?;
                let protocol = input.body_str("Protocol").unwrap_or_default();
                let endpoint = input.body_str("Endpoint").unwrap_or_default();
                if protocol == "sqs" && parse_arn(endpoint, "sqs").is_none() {
                    return Err(invalid("Invalid parameter: SQS endpoint ARN"));
                }
                if matches!(protocol, "http" | "https")
                    && !endpoint.starts_with(&format!("{protocol}://"))
                {
                    return Err(invalid(
                        "Invalid parameter: Endpoint must match the specified protocol",
                    ));
                }
                if protocol == "application" {
                    self.endpoint(ctx, endpoint)?;
                }
                if let Some(p) = attributes(&input.body["Attributes"])
                    .get("FilterPolicy")
                    .and_then(Value::as_str)
                {
                    check_policy(p)?;
                }
            }
            "CreateTopic" => {
                Self::check_protection(input.body_str("DataProtectionPolicy"))?;
            }
            "SetSubscriptionAttributes"
                if input.body_str("AttributeName") == Some("FilterPolicy") =>
            {
                check_policy(input.body_str("AttributeValue").unwrap_or_default())?;
            }
            _ => {}
        }
        Ok(())
    }

    pub(crate) fn after_crud(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
        out: &mut OpOutput,
    ) -> Result<(), CloudError> {
        match op {
            "Subscribe" => {
                let protocol = input.body_str("Protocol").unwrap_or_default();
                if !matches!(protocol, "http" | "https") {
                    return Ok(());
                }
                let arn = output_field(out, "SubscriptionArn").unwrap_or_default();
                let Some(rec) = self
                    .subscriptions(ctx)
                    .into_iter()
                    .find(|r| sub_arn(r) == arn)
                else {
                    return Ok(());
                };
                let token = self.host.ids.hex(64);
                let mut body = rec.body.clone();
                body["Attributes"]["PendingConfirmation"] = json!("true");
                body["Attributes"]["ConfirmationWasAuthenticated"] = json!("false");
                body["ConfirmationToken"] = json!(token);
                self.generic
                    .engine()
                    .replace(&ctx.sandbox, rec, body.clone())?;
                self.confirm_request(ctx, &body, &token);
                if !truthy(&input.body["ReturnSubscriptionArn"]) {
                    set_output_field(out, "SubscriptionArn", &arn, "pending confirmation");
                }
            }
            "CreateTopic" => {
                if let Some(p) = input.body_str("DataProtectionPolicy") {
                    let arn = output_field(out, "TopicArn").unwrap_or_default();
                    self.put_protection(ctx, &arn, p)?;
                }
            }
            "DeleteTopic" => {
                let arn = input.body_str("TopicArn").unwrap_or_default();
                self.forget_protection(ctx, arn);
                for r in self.subscriptions(ctx) {
                    if r.body["TopicArn"] == arn {
                        self.generic
                            .engine()
                            .delete(&ctx.sandbox, SUBSCRIPTION, &r.id);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn confirm_request(&self, ctx: &RequestContext, sub: &Value, token: &str) {
        let topic = sub["TopicArn"].as_str().unwrap_or_default();
        let base = self.base(ctx);
        let body = json!({
            "Type": "SubscriptionConfirmation",
            "MessageId": self.host.ids.uuid().to_string(),
            "Token": token,
            "TopicArn": topic,
            "Message": format!("You have chosen to subscribe to the topic {topic}.\nTo confirm the subscription, visit the SubscribeURL included in this message."),
            "SubscribeURL": format!("{base}/?Action=ConfirmSubscription&TopicArn={topic}&Token={token}"),
            "Timestamp": self.timestamp(),
            "SignatureVersion": "1",
            "Signature": "RU1VTEFUT1I=",
            "SigningCertURL": format!("{base}/_mcle/sns/signing-cert.pem"),
        });
        self.pusher.push(
            &ctx.sandbox,
            Push {
                method: String::new(),
                url: sub["Endpoint"].as_str().unwrap_or_default().to_string(),
                headers: vec![
                    ("content-type".into(), "text/plain; charset=UTF-8".into()),
                    (
                        "x-amz-sns-message-type".into(),
                        "SubscriptionConfirmation".into(),
                    ),
                    ("x-amz-sns-topic-arn".into(), topic.into()),
                ],
                body: body.to_string(),
            },
            Retry::default(),
        );
    }

    pub(crate) fn timestamp(&self) -> String {
        let t = self.host.clock.now();
        let t = t
            .replace_nanosecond(t.millisecond() as u32 * 1_000_000)
            .unwrap_or(t);
        let s = t.format(&Rfc3339).unwrap_or_default();
        if s.contains('.') {
            s
        } else {
            s.replace('Z', ".000Z")
        }
    }

    pub(crate) fn custom(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let out = match op {
            "SetSMSAttributes"
            | "GetSMSAttributes"
            | "CheckIfPhoneNumberIsOptedOut"
            | "OptInPhoneNumber" => return self.sms_op(ctx, op, &input.body),
            "ListPhoneNumbersOptedOut" => return self.sms_op(ctx, op, &input.body),
            "PutDataProtectionPolicy" => {
                self.put_protection(
                    ctx,
                    input.body_str("ResourceArn").unwrap_or_default(),
                    input.body_str("DataProtectionPolicy").unwrap_or_default(),
                )?;
                json!({})
            }
            "GetDataProtectionPolicy" => {
                let arn = input.body_str("ResourceArn").unwrap_or_default();
                json!({"DataProtectionPolicy": self.protection(ctx, arn)?})
            }
            "Publish" => self.publish(ctx, &input.body)?,
            "PublishBatch" => {
                let entries = input.body["PublishBatchRequestEntries"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if entries.is_empty() {
                    return Err(CloudError::invalid(
                        "The batch request doesn't contain any entries.",
                    )
                    .with_code("EmptyBatchRequest"));
                }
                if entries.len() > 10 {
                    return Err(CloudError::invalid(
                        "The batch request contains more entries than permissible.",
                    )
                    .with_code("TooManyEntriesInBatchRequest"));
                }
                let mut ids = HashSet::new();
                if !entries
                    .iter()
                    .all(|e| ids.insert(e["Id"].as_str().unwrap_or_default().to_string()))
                {
                    return Err(CloudError::invalid(
                        "Two or more batch entries in the request have the same Id.",
                    )
                    .with_code("BatchEntryIdsNotDistinct"));
                }
                self.topic(ctx, input.body_str("TopicArn").unwrap_or_default())?;
                let mut ok = Vec::new();
                let mut failed = Vec::new();
                for e in entries {
                    let mut one = e.clone();
                    one["TopicArn"] = input.body["TopicArn"].clone();
                    match self.publish(ctx, &one) {
                        Ok(mut r) => {
                            r["Id"] = e["Id"].clone();
                            ok.push(r);
                        }
                        Err(err) => failed.push(json!({
                            "Id": e["Id"], "Code": err.code, "Message": err.message,
                            "SenderFault": err.http_status < 500,
                        })),
                    }
                }
                json!({"Successful": ok, "Failed": failed})
            }
            "AddPermission" | "RemovePermission" => {
                self.permission(ctx, op, &input.body)?;
                json!({})
            }
            "ListSubscriptionsByTopic" => {
                let topic = input.body_str("TopicArn").unwrap_or_default();
                self.topic(ctx, topic)?;
                let subs: Vec<Value> = self
                    .subscriptions(ctx)
                    .iter()
                    .filter(|r| r.body["TopicArn"] == topic)
                    .map(|r| {
                        json!({
                            "SubscriptionArn": sub_arn(r),
                            "Owner": r.body["Owner"],
                            "Protocol": r.body["Protocol"],
                            "Endpoint": r.body["Endpoint"],
                            "TopicArn": topic,
                        })
                    })
                    .collect();
                json!({ "Subscriptions": subs })
            }
            "ListTagsForResource" => {
                let rec = self.tagged_topic(ctx, &input.body)?;
                json!({ "Tags": tag_list(&rec.body["Tags"]) })
            }
            "TagResource" => {
                let rec = self.tagged_topic(ctx, &input.body)?;
                let mut tags = tag_list(&rec.body["Tags"]);
                for t in tag_list(&input.body["Tags"]) {
                    match tags.iter_mut().find(|e| e["Key"] == t["Key"]) {
                        Some(e) => e["Value"] = t["Value"].clone(),
                        None => tags.push(t),
                    }
                }
                let mut body = rec.body.clone();
                body["Tags"] = json!(tags);
                self.generic.engine().replace(&ctx.sandbox, rec, body)?;
                json!({})
            }
            "UntagResource" => {
                let rec = self.tagged_topic(ctx, &input.body)?;
                let keys = input.body["TagKeys"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let mut tags = tag_list(&rec.body["Tags"]);
                tags.retain(|t| !keys.contains(&t["Key"]));
                let mut body = rec.body.clone();
                body["Tags"] = json!(tags);
                self.generic.engine().replace(&ctx.sandbox, rec, body)?;
                json!({})
            }
            "ConfirmSubscription" => {
                let topic = input.body_str("TopicArn").unwrap_or_default();
                let token = input.body_str("Token").unwrap_or_default();
                self.topic(ctx, topic)?;
                let rec = self
                    .subscriptions(ctx)
                    .into_iter()
                    .find(|r| r.body["TopicArn"] == topic && r.body["ConfirmationToken"] == token)
                    .ok_or_else(|| invalid("Invalid token"))?;
                let mut body = rec.body.clone();
                body["Attributes"]["PendingConfirmation"] = json!("false");
                body["Attributes"]["ConfirmationWasAuthenticated"] =
                    json!(truthy(&input.body["AuthenticateOnUnsubscribe"]).to_string());
                let arn = sub_arn(&rec);
                self.generic.engine().replace(&ctx.sandbox, rec, body)?;
                json!({ "SubscriptionArn": arn })
            }
            _ => return Err(CloudError::not_implemented("sns", op)),
        };
        Ok(OpOutput::json(out))
    }

    pub(crate) fn publish(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let arn = body["TopicArn"]
            .as_str()
            .or_else(|| body["TargetArn"].as_str())
            .unwrap_or_default()
            .to_string();
        if !body["PhoneNumber"].is_null() {
            if !arn.is_empty() {
                return Err(invalid(
                    "Invalid parameter: PhoneNumber cannot be used with TopicArn or TargetArn",
                ));
            }
            let number = crate::sms::phone_number(&body["PhoneNumber"])?;
            let message = body["Message"].as_str().unwrap_or_default();
            if !body["MessageStructure"].is_null() {
                return Err(CloudError::not_implemented(
                    "sns",
                    "MessageStructure for SMS",
                ));
            }
            let id = self.host.ids.uuid().to_string();
            let attrs = attributes(&body["MessageAttributes"]);
            self.text(ctx, number, message, &attrs, id.clone())?;
            return Ok(json!({ "MessageId": id }));
        }
        if arn.is_empty() {
            return Err(invalid(
                "Invalid parameter: TopicArn or TargetArn Reason: no value for required parameter",
            ));
        }
        if arn.contains(":endpoint/") {
            let message = body["Message"].as_str().unwrap_or_default();
            if message.is_empty() {
                return Err(invalid("Invalid parameter: Empty message"));
            }
            let structured = (body["MessageStructure"] == "json")
                .then(|| {
                    serde_json::from_str::<Map<String, Value>>(message)
                        .ok()
                        .filter(|m| m.contains_key("default"))
                        .ok_or_else(|| {
                            invalid("Invalid parameter: Message Structure - No default entry in JSON message body")
                        })
                })
                .transpose()?;
            let id = self.host.ids.uuid().to_string();
            let attrs = attributes(&body["MessageAttributes"]);
            self.push(ctx, &arn, message, structured.as_ref(), &attrs, &id)?;
            return Ok(json!({ "MessageId": id }));
        }
        let topic = self.topic(ctx, &arn)?;
        let message = body["Message"].as_str().unwrap_or_default();
        if message.is_empty() {
            return Err(invalid("Invalid parameter: Empty message"));
        }
        let structured: Option<Map<String, Value>> = if body["MessageStructure"] == "json" {
            let v: Value = serde_json::from_str(message).map_err(|_| {
                invalid("Invalid parameter: Message Structure - JSON message body failed to parse")
            })?;
            let m = v.as_object().cloned().unwrap_or_default();
            if !m.contains_key("default") {
                return Err(invalid(
                    "Invalid parameter: Message Structure - No default entry in JSON message body",
                ));
            }
            Some(m)
        } else {
            None
        };
        let for_protocol = |p: &str| -> String {
            match &structured {
                Some(m) => m
                    .get(p)
                    .or_else(|| m.get("default"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                None => message.to_string(),
            }
        };
        let attrs = attributes(&body["MessageAttributes"]);
        let fifo = arn.ends_with(".fifo") || truthy(&topic.body["Attributes"]["FifoTopic"]);
        let group = body["MessageGroupId"].as_str().map(str::to_string);
        let mut dedup = body["MessageDeduplicationId"].as_str().map(str::to_string);
        let mut seq = None;
        if fifo {
            if group.is_none() {
                return Err(invalid(
                    "Invalid parameter: The MessageGroupId parameter is required for FIFO topics",
                ));
            }
            if dedup.is_none() {
                if !truthy(&topic.body["Attributes"]["ContentBasedDeduplication"]) {
                    return Err(invalid("Invalid parameter: The topic should either have ContentBasedDeduplication enabled or MessageDeduplicationId provided explicitly"));
                }
                dedup = Some(
                    Sha256::digest(message.as_bytes())
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect(),
                );
            }
            seq = Some(format!(
                "{:020}",
                self.host.clock.now().unix_timestamp_nanos() / 1000
            ));
        }
        let id = self.host.ids.uuid().to_string();
        let doc = filter_doc(&attrs);
        let base = self.base(ctx);
        let (account, _) = scope(ctx);
        for sub in self.subscriptions(ctx) {
            let s = &sub.body;
            if s["TopicArn"] != arn.as_str() || truthy(&s["Attributes"]["PendingConfirmation"]) {
                continue;
            }
            if let Some(p) = s["Attributes"]["FilterPolicy"]
                .as_str()
                .filter(|p| !p.is_empty())
            {
                let policy: Value = serde_json::from_str(p).unwrap_or(Value::Null);
                let target = if s["Attributes"]["FilterPolicyScope"] == "MessageBody" {
                    serde_json::from_str(&for_protocol("default")).unwrap_or(Value::Null)
                } else {
                    doc.clone()
                };
                if !filter::matches(&policy, &target) {
                    continue;
                }
            }
            let protocol = s["Protocol"].as_str().unwrap_or_default();
            let raw = truthy(&s["Attributes"]["RawMessageDelivery"]);
            let text = for_protocol(protocol);
            let sub_arn = &sub_arn(&sub);
            let mut envelope = json!({
                "Type": "Notification",
                "MessageId": id,
                "TopicArn": arn,
                "Message": text,
                "Timestamp": self.timestamp(),
                "SignatureVersion": "1",
                "Signature": "RU1VTEFUT1I=",
                "SigningCertURL": format!("{base}/_mcle/sns/signing-cert.pem"),
                "UnsubscribeURL": format!("{base}/?Action=Unsubscribe&SubscriptionArn={sub_arn}"),
            });
            if let Some(subj) = body["Subject"].as_str() {
                envelope["Subject"] = json!(subj);
            }
            if let Some(n) = &seq {
                envelope["SequenceNumber"] = json!(n);
            }
            if !attrs.is_empty() {
                let shown: Map<String, Value> = attrs
                    .iter()
                    .map(|(k, a)| {
                        let v = a["StringValue"].as_str().or(a["BinaryValue"].as_str());
                        (k.clone(), json!({"Type": a["DataType"], "Value": v}))
                    })
                    .collect();
                envelope["MessageAttributes"] = Value::Object(shown);
            }
            match protocol {
                "sqs" => {
                    let Some((qa, qr, qn)) =
                        s["Endpoint"].as_str().and_then(|e| parse_arn(e, "sqs"))
                    else {
                        continue;
                    };
                    let key = format!("sqs/{qa}/{qr}/{qn}");
                    let Some(cfg) = self.queues.config(&ctx.sandbox, &key) else {
                        continue;
                    };
                    let (msg_body, msg_attrs) = if raw {
                        (text.clone(), Value::Object(attrs.clone()))
                    } else {
                        (envelope.to_string(), json!({}))
                    };
                    let _ = self.queues.send(
                        &ctx.sandbox,
                        &key,
                        NewMessage {
                            body: msg_body,
                            meta: json!({"attributes": msg_attrs, "system": null, "sender": account}),
                            delay: None,
                            group: if cfg.fifo { group.clone() } else { None },
                            dedup: if cfg.fifo { dedup.clone() } else { None },
                            id: None,
                        },
                    );
                }
                "http" | "https" => {
                    let mut headers = vec![
                        ("content-type".into(), "text/plain; charset=UTF-8".into()),
                        ("x-amz-sns-message-type".into(), "Notification".into()),
                        ("x-amz-sns-message-id".into(), id.clone()),
                        ("x-amz-sns-topic-arn".into(), arn.clone()),
                        ("x-amz-sns-subscription-arn".into(), sub_arn.clone()),
                    ];
                    if raw {
                        headers.push(("x-amz-sns-rawdelivery".into(), "true".into()));
                    }
                    self.pusher.push(
                        &ctx.sandbox,
                        Push {
                            method: String::new(),
                            url: s["Endpoint"].as_str().unwrap_or_default().to_string(),
                            headers,
                            body: if raw { text } else { envelope.to_string() },
                        },
                        Retry::default(),
                    );
                }
                "lambda" => {
                    let endpoint = s["Endpoint"].as_str().unwrap_or_default();
                    let mut sns = envelope.clone();
                    if let Some(o) = sns.as_object_mut() {
                        for (from, to) in [
                            ("SigningCertURL", "SigningCertUrl"),
                            ("UnsubscribeURL", "UnsubscribeUrl"),
                        ] {
                            if let Some(v) = o.remove(from) {
                                o.insert(to.into(), v);
                            }
                        }
                        o.entry("Subject").or_insert(Value::Null);
                        o.entry("MessageAttributes").or_insert(json!({}));
                    }
                    let event = json!({"Records": [{
                        "EventSource": "aws:sns",
                        "EventVersion": "1.0",
                        "EventSubscriptionArn": sub_arn,
                        "Sns": sns,
                    }]});
                    let p: Vec<&str> = endpoint.split(':').collect();
                    let to = Scope::Aws {
                        account: p.get(4).copied().unwrap_or(account.as_str()).to_string(),
                        region: p.get(3).copied().unwrap_or("us-east-1").to_string(),
                    };
                    mcle_engine_pubsub::relay::send(
                        &self.host,
                        ctx,
                        &to,
                        "aws:lambda:Invoke",
                        endpoint,
                        json!({"FunctionName": endpoint, "Payload": event}),
                    );
                }
                "sms" => {
                    let number = s["Endpoint"].as_str().unwrap_or_default();
                    // One bad subscriber does not fail the publish.
                    let _ = self.text(ctx, number, &text, &attrs, format!("{id}/{}", sub.name));
                }
                "application" => {
                    let endpoint = s["Endpoint"].as_str().unwrap_or_default();
                    // One disabled device does not fail the publish.
                    let _ = self.push(
                        ctx,
                        endpoint,
                        &text,
                        structured.as_ref(),
                        &attrs,
                        &format!("{id}/{}", sub.name).replace('/', "-"),
                    );
                }
                // Email and Firehose endpoints are not delivered to.
                _ => {}
            }
        }
        let mut out = json!({ "MessageId": id });
        if let Some(n) = seq {
            out["SequenceNumber"] = json!(n);
        }
        Ok(out)
    }
}
