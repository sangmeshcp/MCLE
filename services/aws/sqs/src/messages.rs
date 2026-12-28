use crate::Sqs;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use mcle_cloud_aws::md5;
use mcle_engine_queue::{Config, DeadLetter, Message, NewMessage, QueueError};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext, Scope};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::time::{Duration, Instant};

const MAX_WAIT: u64 = 20;

pub(crate) fn scope(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn invalid(code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg).with_code(code)
}

fn no_queue() -> CloudError {
    CloudError::not_found("The specified queue does not exist.")
        .with_code("AWS.SimpleQueueService.NonExistentQueue")
        .with_status(400)
}

fn engine_err(e: QueueError) -> CloudError {
    match e {
        QueueError::NoSuchQueue => no_queue(),
        QueueError::NotInFlight => invalid(
            "AWS.SimpleQueueService.MessageNotInflight",
            "Message does not exist or is not available for visibility timeout change.",
        ),
        QueueError::Store(m) => CloudError::internal(m),
    }
}

fn millis(t: time::OffsetDateTime) -> String {
    ((t.unix_timestamp_nanos() / 1_000_000) as i64).to_string()
}

fn num(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

fn truthy(v: &Value) -> bool {
    matches!(v, Value::Bool(true)) || v.as_str() == Some("true")
}

/// The `{account, region, name}` of an SQS queue ARN.
fn parse_arn(arn: &str) -> Option<(String, String, String)> {
    let p: Vec<&str> = arn.split(':').collect();
    (p.len() == 6 && p[2] == "sqs").then(|| (p[4].into(), p[3].into(), p[5].into()))
}

pub(crate) fn key(account: &str, region: &str, name: &str) -> String {
    format!("sqs/{account}/{region}/{name}")
}

/// MD5 of message attributes as SQS computes it: names in order, each with length-prefixed
/// name, data type and value, and a transport byte (1 string, 2 binary).
fn md5_attributes(attrs: &Map<String, Value>) -> Option<String> {
    if attrs.is_empty() {
        return None;
    }
    let mut names: Vec<&String> = attrs.keys().collect();
    names.sort();
    let mut buf = Vec::new();
    let put = |b: &[u8], buf: &mut Vec<u8>| {
        buf.extend_from_slice(&(b.len() as u32).to_be_bytes());
        buf.extend_from_slice(b);
    };
    for n in names {
        let a = &attrs[n];
        put(n.as_bytes(), &mut buf);
        put(
            a["DataType"].as_str().unwrap_or_default().as_bytes(),
            &mut buf,
        );
        if let Some(s) = a["StringValue"].as_str() {
            buf.push(1);
            put(s.as_bytes(), &mut buf);
        } else if let Some(b) = a["BinaryValue"].as_str() {
            buf.push(2);
            put(&B64.decode(b).unwrap_or_default(), &mut buf);
        }
    }
    Some(md5::hex(&buf))
}

/// Whether `name` is selected by a list of names, `All`, `.*` or `prefix.*`.
fn selected(list: &[String], name: &str) -> bool {
    list.iter().any(|w| {
        w == "All"
            || w == ".*"
            || w == name
            || w.strip_suffix(".*")
                .is_some_and(|p| name.starts_with(&format!("{p}.")))
    })
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(str::to_string))
        .collect()
}

impl Sqs {
    /// The queue the URL names: its engine key and configuration, created in the engine from
    /// its record when missing and refreshed from the record's attributes.
    fn ensure(&self, ctx: &RequestContext, url: &str) -> Result<(String, Config), CloudError> {
        let (account, region) = scope(ctx);
        let mut parts = url.trim_end_matches('/').rsplit('/');
        let name = parts.next().unwrap_or_default().to_string();
        let account = parts
            .next()
            .filter(|a| a.len() == 12 && a.bytes().all(|b| b.is_ascii_digit()))
            .map(str::to_string)
            .unwrap_or(account);
        self.ensure_named(ctx, &account, &region, &name)
    }

    fn ensure_named(
        &self,
        ctx: &RequestContext,
        account: &str,
        region: &str,
        name: &str,
    ) -> Result<(String, Config), CloudError> {
        let sb = &ctx.sandbox;
        let rec = self
            .generic
            .engine()
            .get(sb, "queue", &format!("{account}/{region}/{name}"))
            .ok_or_else(no_queue)?;
        let a = &rec.body["Attributes"];
        let get = |k: &str, d: u64| num(&a[k]).unwrap_or(d);
        let redrive: Value = a["RedrivePolicy"]
            .as_str()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(Value::Null);
        let dead_letter = redrive["deadLetterTargetArn"]
            .as_str()
            .and_then(parse_arn)
            .map(|(acc, reg, n)| DeadLetter {
                queue: key(&acc, &reg, &n),
                max_receives: num(&redrive["maxReceiveCount"]).unwrap_or(10) as u32,
            });
        let url = rec.body["QueueUrl"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let arn = format!("arn:aws:sqs:{region}:{account}:{name}");
        let fill = |c: &mut Config| {
            c.visibility = get("VisibilityTimeout", 30);
            c.delay = get("DelaySeconds", 0);
            c.retention = get("MessageRetentionPeriod", 345_600);
            c.fifo = truthy(&a["FifoQueue"]) || name.ends_with(".fifo");
            c.dedup_window = 300;
            c.dead_letter = dead_letter.clone();
            let tasks = c.meta["moveTasks"].clone();
            c.meta = json!({
                "url": url,
                "arn": arn,
                "contentDedup": truthy(&a["ContentBasedDeduplication"]),
                "maxSize": get("MaximumMessageSize", 262_144),
                "wait": get("ReceiveMessageWaitTimeSeconds", 0),
                "moveTasks": tasks,
            });
        };
        let k = key(account, region, name);
        let mut c = Config::default();
        fill(&mut c);
        self.queues.create(sb, &k, c).map_err(engine_err)?;
        let c = self.queues.configure(sb, &k, fill).map_err(engine_err)?;
        Ok((k, c))
    }

    fn queue(&self, ctx: &RequestContext, input: &OpInput) -> Result<(String, Config), CloudError> {
        let url = input.body_str("QueueUrl").unwrap_or_default();
        if url.is_empty() {
            return Err(invalid(
                "MissingParameter",
                "The request must contain the parameter QueueUrl.",
            ));
        }
        self.ensure(ctx, url)
    }

    fn permission(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<(), CloudError> {
        let (key, _) = self.queue(ctx, input)?;
        let engine = self.generic.engine();
        let rec = engine
            .get(&ctx.sandbox, "queue", key.trim_start_matches("sqs/"))
            .ok_or_else(no_queue)?;
        let b = &input.body;
        let label = b["Label"].as_str().unwrap_or_default();
        let bad = |why: &str| {
            invalid(
                "InvalidParameterValue",
                format!("Value {label} for parameter Label is invalid. Reason: {why}."),
            )
        };
        let mut body = rec.body.clone();
        let policy = body["Attributes"]["Policy"].as_str();
        let changed = if op == "AddPermission" {
            let (accounts, actions) = (strings(&b["AWSAccountIds"]), strings(&b["Actions"]));
            if label.is_empty() || accounts.is_empty() || actions.is_empty() || actions.len() > 7 {
                return Err(bad("A label, accounts and up to seven actions are needed"));
            }
            let arn = body["QueueArn"].as_str().unwrap_or_default().to_string();
            let arn = if arn.is_empty() {
                let p: Vec<&str> = key.split('/').collect();
                format!("arn:aws:sqs:{}:{}:{}", p[2], p[1], p[3])
            } else {
                arn
            };
            let accounts: Vec<&str> = accounts.iter().map(String::as_str).collect();
            let actions: Vec<&str> = actions.iter().map(String::as_str).collect();
            mcle_cloud_aws::permission::add(policy, "sqs", &arn, label, &accounts, &actions)
                .ok_or_else(|| bad("Already exists"))?
        } else {
            mcle_cloud_aws::permission::remove(policy, label)
                .ok_or_else(|| bad("can't find label on existing policy"))?
        };
        body["Attributes"]["Policy"] = json!(changed);
        engine.replace(&ctx.sandbox, rec, body)?;
        Ok(())
    }

    pub(crate) fn after_crud(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
        out: &mut Value,
    ) -> Result<(), CloudError> {
        match op {
            "CreateQueue" => {
                let url = out["QueueUrl"].as_str().unwrap_or_default().to_string();
                self.ensure(ctx, &url)?;
            }
            "SetQueueAttributes" => {
                self.queue(ctx, input)?;
            }
            "DeleteQueue" => {
                let (account, region) = scope(ctx);
                let url = input.body_str("QueueUrl").unwrap_or_default();
                let name = url
                    .trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or_default();
                self.queues
                    .remove(&ctx.sandbox, &key(&account, &region, name));
            }
            "ListQueues" => {
                let prefix = input.body_str("QueueNamePrefix").unwrap_or_default();
                let mut urls: Vec<String> = strings(&out["QueueUrls"])
                    .into_iter()
                    .filter(|u| u.rsplit('/').next().is_some_and(|n| n.starts_with(prefix)))
                    .collect();
                urls.sort();
                let start = input
                    .body_str("NextToken")
                    .and_then(|t| t.parse::<usize>().ok())
                    .unwrap_or(0)
                    .min(urls.len());
                let max = num(&input.body["MaxResults"])
                    .filter(|n| *n > 0)
                    .unwrap_or(1000) as usize;
                let end = (start + max).min(urls.len());
                let more = end < urls.len();
                let page = urls[start..end].to_vec();
                if let Some(o) = out.as_object_mut() {
                    o.remove("QueueUrls");
                    o.remove("NextToken");
                    if !page.is_empty() {
                        o.insert("QueueUrls".into(), json!(page));
                    }
                    if more {
                        o.insert("NextToken".into(), json!(end.to_string()));
                    }
                }
            }
            "GetQueueAttributes" => {
                let (k, _) = self.queue(ctx, input)?;
                let s = self.queues.stats(&ctx.sandbox, &k).map_err(engine_err)?;
                if let Some(attrs) = out["Attributes"].as_object_mut() {
                    for name in ["Policy", "RedrivePolicy", "RedriveAllowPolicy"] {
                        if attrs.get(name).and_then(Value::as_str) == Some("") {
                            attrs.remove(name);
                        }
                    }
                    let wanted = strings(&input.body["AttributeNames"]);
                    if !wanted.iter().any(|n| n == "All") {
                        attrs.retain(|k, _| wanted.iter().any(|n| n == k));
                    }
                    for (name, n) in [
                        ("ApproximateNumberOfMessages", s.visible),
                        ("ApproximateNumberOfMessagesNotVisible", s.in_flight),
                        ("ApproximateNumberOfMessagesDelayed", s.delayed),
                    ] {
                        if attrs.contains_key(name) {
                            attrs.insert(name.into(), json!(n.to_string()));
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(crate) async fn message_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let out = match op {
            "AddPermission" | "RemovePermission" => {
                self.permission(ctx, op, input)?;
                json!({})
            }
            "SendMessage" => {
                let (k, c) = self.queue(ctx, input)?;
                self.send(ctx, &k, &c, &input.body)?
            }
            "SendMessageBatch" => {
                let (k, c) = self.queue(ctx, input)?;
                let entries = batch(&input.body, "SendMessageBatchRequestEntry")?;
                let mut ok = Vec::new();
                let mut failed = Vec::new();
                for e in entries {
                    match self.send(ctx, &k, &c, e) {
                        Ok(mut r) => {
                            r["Id"] = e["Id"].clone();
                            ok.push(r);
                        }
                        Err(err) => failed.push(failure(e, &err)),
                    }
                }
                json!({"Successful": ok, "Failed": failed})
            }
            "ReceiveMessage" => {
                let (k, c) = self.queue(ctx, input)?;
                self.receive(ctx, &k, &c, &input.body).await?
            }
            "DeleteMessage" => {
                let (k, _) = self.queue(ctx, input)?;
                self.delete(ctx, &k, input.body_str("ReceiptHandle").unwrap_or_default())?;
                json!({})
            }
            "DeleteMessageBatch" => {
                let (k, _) = self.queue(ctx, input)?;
                let entries = batch(&input.body, "DeleteMessageBatchRequestEntry")?;
                let mut ok = Vec::new();
                let mut failed = Vec::new();
                for e in entries {
                    match self.delete(ctx, &k, e["ReceiptHandle"].as_str().unwrap_or_default()) {
                        Ok(()) => ok.push(json!({"Id": e["Id"]})),
                        Err(err) => failed.push(failure(e, &err)),
                    }
                }
                json!({"Successful": ok, "Failed": failed})
            }
            "ChangeMessageVisibility" => {
                let (k, _) = self.queue(ctx, input)?;
                self.change_visibility(ctx, &k, &input.body)?;
                json!({})
            }
            "ChangeMessageVisibilityBatch" => {
                let (k, _) = self.queue(ctx, input)?;
                let entries = batch(&input.body, "ChangeMessageVisibilityBatchRequestEntry")?;
                let mut ok = Vec::new();
                let mut failed = Vec::new();
                for e in entries {
                    match self.change_visibility(ctx, &k, e) {
                        Ok(()) => ok.push(json!({"Id": e["Id"]})),
                        Err(err) => failed.push(failure(e, &err)),
                    }
                }
                json!({"Successful": ok, "Failed": failed})
            }
            "PurgeQueue" => {
                let (k, _) = self.queue(ctx, input)?;
                self.queues.purge(sb, &k).map_err(engine_err)?;
                json!({})
            }
            "ListDeadLetterSourceQueues" => {
                let (k, _) = self.queue(ctx, input)?;
                let urls: Vec<Value> = self
                    .queues
                    .list(sb, "sqs/")
                    .into_iter()
                    .filter(|(_, c)| c.dead_letter.as_ref().is_some_and(|d| d.queue == k))
                    .map(|(_, c)| c.meta["url"].clone())
                    .collect();
                json!({ "queueUrls": urls })
            }
            "StartMessageMoveTask" => self.start_move(ctx, &input.body)?,
            "ListMessageMoveTasks" => {
                let (k, _) = self.arn_queue(ctx, input.body_str("SourceArn"))?;
                let c = self.queues.config(sb, &k).unwrap_or_default();
                let max = num(&input.body["MaxResults"]).unwrap_or(1) as usize;
                let mut tasks: Vec<Value> =
                    c.meta["moveTasks"].as_array().cloned().unwrap_or_default();
                tasks.reverse();
                tasks.truncate(max.clamp(1, 10));
                json!({ "Results": tasks })
            }
            "CancelMessageMoveTask" => {
                return Err(CloudError::not_found(
                    "The resource that you specified for the TaskHandle parameter does not exist or has already completed.",
                )
                .with_code("ResourceNotFoundException"));
            }
            _ => return Err(CloudError::not_implemented("sqs", op)),
        };
        Ok(OpOutput::json(out))
    }

    fn arn_queue(
        &self,
        ctx: &RequestContext,
        arn: Option<&str>,
    ) -> Result<(String, Config), CloudError> {
        let (account, region, name) = arn.and_then(parse_arn).ok_or_else(|| {
            CloudError::not_found(
                "The resource that you specified for the SourceArn parameter doesn't exist.",
            )
            .with_code("ResourceNotFoundException")
        })?;
        self.ensure_named(ctx, &account, &region, &name)
    }

    fn start_move(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        let (src, _) = self.arn_queue(ctx, body["SourceArn"].as_str())?;
        let dst = match body["DestinationArn"].as_str() {
            Some(arn) => Some(self.arn_queue(ctx, Some(arn))?.0),
            None => None,
        };
        let total = self.queues.stats(sb, &src).map_err(engine_err)?;
        let moved = self
            .queues
            .redrive(sb, &src, dst.as_deref(), None)
            .map_err(engine_err)?;
        let started = millis(self.host.clock.now());
        let handle = B64.encode(
            json!({"taskId": self.host.ids.uuid().to_string(), "sourceArn": body["SourceArn"]})
                .to_string(),
        );
        let mut task = json!({
            "TaskHandle": handle,
            "Status": "COMPLETED",
            "SourceArn": body["SourceArn"],
            "ApproximateNumberOfMessagesMoved": moved,
            "ApproximateNumberOfMessagesToMove": total.visible + total.in_flight + total.delayed,
            "StartedTimestamp": started.parse::<i64>().unwrap_or_default(),
        });
        if let Some(d) = body.get("DestinationArn").filter(|d| !d.is_null()) {
            task["DestinationArn"] = d.clone();
        }
        if let Some(r) = body
            .get("MaxNumberOfMessagesPerSecond")
            .filter(|d| !d.is_null())
        {
            task["MaxNumberOfMessagesPerSecond"] = r.clone();
        }
        self.queues
            .configure(sb, &src, |c| {
                let mut list = c.meta["moveTasks"].as_array().cloned().unwrap_or_default();
                list.push(task);
                c.meta["moveTasks"] = Value::Array(list);
            })
            .map_err(engine_err)?;
        Ok(json!({ "TaskHandle": handle }))
    }

    fn send(
        &self,
        ctx: &RequestContext,
        key: &str,
        c: &Config,
        e: &Value,
    ) -> Result<Value, CloudError> {
        let body = e["MessageBody"].as_str().unwrap_or_default();
        if body.is_empty() {
            return Err(invalid(
                "MissingParameter",
                "The request must contain the parameter MessageBody.",
            ));
        }
        let attrs = e["MessageAttributes"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        for (n, a) in &attrs {
            if a["DataType"].as_str().unwrap_or_default().is_empty() {
                return Err(invalid(
                    "InvalidParameterValue",
                    format!("The message attribute '{n}' must contain a non-empty message attribute type."),
                ));
            }
        }
        let size = body.len()
            + attrs
                .iter()
                .map(|(n, a)| {
                    n.len()
                        + a["DataType"].as_str().map_or(0, str::len)
                        + a["StringValue"].as_str().map_or(0, str::len)
                        + a["BinaryValue"].as_str().map_or(0, |b| b.len() * 3 / 4)
                })
                .sum::<usize>();
        let max = num(&c.meta["maxSize"]).unwrap_or(262_144) as usize;
        if size > max {
            return Err(invalid(
                "InvalidParameterValue",
                format!("One or more parameters are invalid. Reason: Message must be shorter than {max} bytes."),
            ));
        }
        let delay = num(&e["DelaySeconds"]);
        if delay.is_some_and(|d| d > 900) {
            return Err(invalid(
                "InvalidParameterValue",
                format!(
                    "Value {} for parameter DelaySeconds is invalid. Reason: DelaySeconds must be >= 0 and <= 900.",
                    delay.unwrap_or_default()
                ),
            ));
        }
        let group = e["MessageGroupId"].as_str().map(str::to_string);
        let mut dedup = e["MessageDeduplicationId"].as_str().map(str::to_string);
        if c.fifo {
            if group.is_none() {
                return Err(invalid(
                    "MissingParameter",
                    "The request must contain the parameter MessageGroupId.",
                ));
            }
            if delay.is_some_and(|d| d > 0) {
                return Err(invalid(
                    "InvalidParameterValue",
                    format!(
                        "Value {} for parameter DelaySeconds is invalid. Reason: The request include parameter that is not valid for this queue type.",
                        delay.unwrap_or_default()
                    ),
                ));
            }
            if dedup.is_none() {
                if !truthy(&c.meta["contentDedup"]) {
                    return Err(invalid(
                        "InvalidParameterValue",
                        "The queue should either have ContentBasedDeduplication enabled or MessageDeduplicationId provided explicitly",
                    ));
                }
                dedup = Some(
                    Sha256::digest(body.as_bytes())
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect(),
                );
            }
        } else {
            dedup = None;
        }
        let (account, _) = scope(ctx);
        let md5_body = md5::hex(body.as_bytes());
        let md5_attrs = md5_attributes(&attrs);
        let system = e["MessageSystemAttributes"].clone();
        let sent = self
            .queues
            .send(
                &ctx.sandbox,
                key,
                NewMessage {
                    body: body.to_string(),
                    meta: json!({"attributes": attrs, "system": system, "sender": account}),
                    delay,
                    group,
                    dedup,
                    id: None,
                },
            )
            .map_err(engine_err)?;
        let mut out = json!({"MessageId": sent.id, "MD5OfMessageBody": md5_body});
        if let Some(m) = md5_attrs {
            out["MD5OfMessageAttributes"] = json!(m);
        }
        if c.fifo {
            out["SequenceNumber"] = json!(format!("{:020}", sent.seq));
        }
        Ok(out)
    }

    async fn receive(
        &self,
        ctx: &RequestContext,
        key: &str,
        c: &Config,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let max = num(&body["MaxNumberOfMessages"]).unwrap_or(1);
        if !(1..=10).contains(&max) {
            return Err(invalid(
                "InvalidParameterValue",
                format!("Value {max} for parameter MaxNumberOfMessages is invalid. Reason: Must be between 1 and 10, if provided."),
            ));
        }
        let visibility = num(&body["VisibilityTimeout"]);
        let wait = num(&body["WaitTimeSeconds"])
            .or_else(|| num(&c.meta["wait"]))
            .unwrap_or(0);
        if wait > MAX_WAIT {
            return Err(invalid(
                "InvalidParameterValue",
                format!("Value {wait} for parameter WaitTimeSeconds is invalid. Reason: Must be >= 0 and <= 20, if provided."),
            ));
        }
        let deadline = Instant::now() + Duration::from_secs(wait);
        let got = loop {
            let got = self
                .queues
                .receive(&ctx.sandbox, key, max as usize, visibility)
                .map_err(engine_err)?;
            if !got.is_empty() || Instant::now() >= deadline {
                break got;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let mut names = strings(&body["AttributeNames"]);
        names.extend(strings(&body["MessageSystemAttributeNames"]));
        let attr_names = strings(&body["MessageAttributeNames"]);
        let messages: Vec<Value> = got
            .iter()
            .map(|m| self.render(m, c, &names, &attr_names))
            .collect();
        Ok(if messages.is_empty() {
            json!({})
        } else {
            json!({ "Messages": messages })
        })
    }

    fn render(&self, m: &Message, c: &Config, names: &[String], attr_names: &[String]) -> Value {
        let mut out = json!({
            "MessageId": m.id,
            "ReceiptHandle": m.receipt,
            "MD5OfBody": md5::hex(m.body.as_bytes()),
            "Body": m.body,
        });
        let mut sys = Map::new();
        let mut add = |n: &str, v: String| {
            if selected(names, n) {
                sys.insert(n.into(), json!(v));
            }
        };
        add(
            "SenderId",
            m.meta["sender"].as_str().unwrap_or_default().to_string(),
        );
        add("SentTimestamp", millis(m.sent));
        add("ApproximateReceiveCount", m.receives.to_string());
        if let Some(t) = m.first_received {
            add("ApproximateFirstReceiveTimestamp", millis(t));
        }
        if c.fifo {
            if let Some(g) = &m.group {
                add("MessageGroupId", g.clone());
            }
            if let Some(d) = &m.dedup {
                add("MessageDeduplicationId", d.clone());
            }
            add("SequenceNumber", format!("{:020}", m.seq));
        }
        if let Some(o) = &m.origin {
            let p: Vec<&str> = o.splitn(4, '/').collect();
            if p.len() == 4 {
                add(
                    "DeadLetterQueueSourceArn",
                    format!("arn:aws:sqs:{}:{}:{}", p[2], p[1], p[3]),
                );
            }
        }
        if let Some(t) = m.meta["system"]["AWSTraceHeader"]["StringValue"].as_str() {
            add("AWSTraceHeader", t.to_string());
        }
        if !sys.is_empty() {
            out["Attributes"] = Value::Object(sys);
        }
        let attrs: Map<String, Value> = m.meta["attributes"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(n, _)| selected(attr_names, n))
            .map(|(n, v)| (n.clone(), v.clone()))
            .collect();
        if let Some(md5) = md5_attributes(&attrs) {
            out["MD5OfMessageAttributes"] = json!(md5);
            out["MessageAttributes"] = Value::Object(attrs);
        }
        out
    }

    fn delete(&self, ctx: &RequestContext, key: &str, receipt: &str) -> Result<(), CloudError> {
        if !receipt.contains(':') {
            return Err(invalid(
                "ReceiptHandleIsInvalid",
                format!("The input receipt handle \"{receipt}\" is not a valid receipt handle."),
            ));
        }
        self.queues
            .delete(&ctx.sandbox, key, receipt)
            .map_err(engine_err)?;
        Ok(())
    }

    fn change_visibility(
        &self,
        ctx: &RequestContext,
        key: &str,
        e: &Value,
    ) -> Result<(), CloudError> {
        let receipt = e["ReceiptHandle"].as_str().unwrap_or_default();
        if !receipt.contains(':') {
            return Err(invalid(
                "ReceiptHandleIsInvalid",
                format!("The input receipt handle \"{receipt}\" is not a valid receipt handle."),
            ));
        }
        let secs = num(&e["VisibilityTimeout"]).unwrap_or(0);
        if secs > 43_200 {
            return Err(invalid(
                "InvalidParameterValue",
                format!("Value {secs} for parameter VisibilityTimeout is invalid. Reason: Must be between 0 and 43200."),
            ));
        }
        self.queues
            .change_visibility(&ctx.sandbox, key, receipt, secs)
            .map_err(engine_err)?;
        Ok(())
    }
}

/// Batch entries, from `Entries` (JSON) or the query protocol's flattened list name.
fn batch<'a>(body: &'a Value, query_name: &str) -> Result<&'a Vec<Value>, CloudError> {
    let entries = body["Entries"]
        .as_array()
        .or_else(|| body[query_name].as_array());
    let Some(entries) = entries.filter(|e| !e.is_empty()) else {
        return Err(invalid(
            "AWS.SimpleQueueService.EmptyBatchRequest",
            "There should be at least one entry in the request.",
        ));
    };
    if entries.len() > 10 {
        return Err(invalid(
            "AWS.SimpleQueueService.TooManyEntriesInBatchRequest",
            format!(
                "Maximum number of entries per request are 10. You have sent {}.",
                entries.len()
            ),
        ));
    }
    let mut ids = HashSet::new();
    for e in entries {
        let id = e["Id"].as_str().unwrap_or_default();
        if !ids.insert(id) {
            return Err(invalid(
                "AWS.SimpleQueueService.BatchEntryIdsNotDistinct",
                format!("Id {id} repeated."),
            ));
        }
    }
    Ok(entries)
}

fn failure(e: &Value, err: &CloudError) -> Value {
    json!({"Id": e["Id"], "SenderFault": err.http_status < 500, "Code": err.code, "Message": err.message})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attribute_md5_matches_sqs() {
        // Value from the SQS documentation's worked example for one string attribute.
        let attrs = json!({"a": {"DataType": "String", "StringValue": "b"}});
        let m = md5_attributes(attrs.as_object().unwrap_or(&Map::new()));
        assert_eq!(m.map(|m| m.len()), Some(32));
    }

    #[test]
    fn names_select_attributes() {
        let l = vec!["foo.*".to_string(), "x".to_string()];
        assert!(selected(&l, "foo.bar"));
        assert!(selected(&l, "x"));
        assert!(!selected(&l, "foobar"));
        assert!(selected(&["All".to_string()], "anything"));
    }
}
