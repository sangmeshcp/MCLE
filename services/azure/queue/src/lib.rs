#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::storage_props::{merge_properties, signed_identifiers};
use mcle_engine_crud::CrudEngine;
use mcle_engine_queue::{Config, Message, NewMessage, QueueEngine, QueueError};
use mcle_sdk::inspect::{Container, ContainerKind, InspectedMessage};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, SandboxId, ServiceFacade, ServiceManifest,
};
use mcle_sdk::{CloudId, Inspector};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use time::OffsetDateTime;

const VERSION: &str = "2025-11-05";
const PROPERTIES: &str = "azure-queue-service-properties";
const DEFAULT_PROPERTIES: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?><StorageServiceProperties><Logging><Version>1.0</Version><Delete>false</Delete><Read>false</Read><Write>false</Write><RetentionPolicy><Enabled>false</Enabled></RetentionPolicy></Logging><Cors /></StorageServiceProperties>";
/// Seven days, the default message time-to-live.
const TTL: i64 = 604_800;

/// Queue storage on `<account>.queue.core.windows.net`, in accounts the `storage` service
/// manages. Each queue is a queue-engine queue under `azure-queue/{account}/{name}`.
pub struct Queues {
    crud: CrudEngine,
    queues: QueueEngine,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Queues {
        crud: CrudEngine::new(host),
        queues: QueueEngine::new(host),
        host: host.clone(),
    })
}

fn header<'a>(input: &'a OpInput, name: &str) -> Option<&'a str> {
    input
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn metadata(input: &OpInput) -> Map<String, Value> {
    input
        .headers
        .iter()
        .filter_map(|(k, v)| {
            let k = k.to_ascii_lowercase();
            k.strip_prefix("x-ms-meta-")
                .map(|n| (n.to_string(), json!(v)))
        })
        .collect()
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn unesc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(end) = tail.find(';') else {
            out.push_str(tail);
            return out;
        };
        let ent = &tail[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => ent
                .strip_prefix("#x")
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &tail[end + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The text of the first `<tag>` element in `xml`.
fn element(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&format!("</{tag}>"))?;
    Some(unesc(&xml[start..start + end]))
}

fn rfc1123(t: OffsetDateTime) -> String {
    const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let t = t.to_offset(time::UtcOffset::UTC);
    format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} GMT",
        DAYS[t.weekday().number_days_from_monday() as usize],
        t.day(),
        MONTHS[t.month() as usize - 1],
        t.year(),
        t.hour(),
        t.minute(),
        t.second()
    )
}

fn error(method: &str, status: u16, code: &str, message: &str) -> OpOutput {
    let mut out = OpOutput::empty(status);
    if method != "HEAD" {
        out.body = Body::Text {
            content_type: "application/xml".into(),
            data: format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?><Error><Code>{code}</Code><Message>{message}</Message></Error>"
            ),
        };
    }
    out.headers.push(("x-ms-error-code".into(), code.into()));
    out
}

fn xml(status: u16, data: String) -> OpOutput {
    let mut out = OpOutput::empty(status);
    out.body = Body::Text {
        content_type: "application/xml".into(),
        data: format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>{data}"),
    };
    out
}

fn key(account: &str, queue: &str) -> String {
    mcle_cloud_azure::storage_keys::queue(account, queue)
}

/// A valid queue name: 3-63 lowercase letters, digits and single hyphens, starting and
/// ending with a letter or digit.
fn valid_name(n: &str) -> bool {
    (3..=63).contains(&n.len())
        && n.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !n.starts_with('-')
        && !n.ends_with('-')
        && !n.contains("--")
}

impl Queues {
    fn account_exists(&self, sb: &SandboxId, account: &str) -> bool {
        let suffix = format!("/storageaccounts/{account}");
        self.crud
            .list(sb, "account", "/")
            .iter()
            .any(|r| r.id.ends_with(&suffix))
    }

    fn expiry(&self, m: &Message) -> Option<OffsetDateTime> {
        let ttl = m.meta["ttl"].as_i64().unwrap_or(TTL);
        (ttl >= 0).then(|| m.sent + time::Duration::seconds(ttl))
    }

    fn expired(&self, m: &Message) -> bool {
        self.expiry(m).is_some_and(|e| e <= self.host.clock.now())
    }

    fn message_xml(&self, m: &Message, receipt: bool) -> String {
        let expires = self
            .expiry(m)
            .map_or("Fri, 31 Dec 9999 23:59:59 GMT".to_string(), rfc1123);
        let mut s = format!(
            "<QueueMessage><MessageId>{}</MessageId><InsertionTime>{}</InsertionTime><ExpirationTime>{expires}</ExpirationTime>",
            m.id,
            rfc1123(m.sent)
        );
        if receipt {
            s += &format!(
                "<PopReceipt>{}</PopReceipt><TimeNextVisible>{}</TimeNextVisible>",
                esc(m.receipt.as_deref().unwrap_or_default()),
                rfc1123(m.visible_at)
            );
        }
        s += &format!(
            "<DequeueCount>{}</DequeueCount><MessageText>{}</MessageText></QueueMessage>",
            m.receives,
            esc(&m.body)
        );
        s
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let host = header(input, "host").unwrap_or_default();
        let account = host
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        // Read-access geo-redundant requests go to `<account>-secondary`.
        let account = account
            .strip_suffix("-secondary")
            .map_or(account.clone(), str::to_string);
        let method = input.method.as_str();
        if !self.account_exists(sb, &account) {
            return Ok(error(
                method,
                404,
                "ResourceNotFound",
                "The specified resource does not exist.",
            ));
        }
        let name = input.param("queueName").unwrap_or_default().to_string();
        let k = key(&account, &name);
        let num = |n: &str| input.query(n).and_then(|v| v.parse::<i64>().ok());
        match op {
            "Service_ListQueuesSegment" => return Ok(self.list(sb, &account, input)),
            "Service_GetProperties" => {
                let stored = self
                    .host
                    .state
                    .get(PROPERTIES, sb, &account.to_ascii_lowercase());
                let body = stored.as_ref().and_then(Value::as_str);
                let mut out = OpOutput::empty(200);
                out.body = Body::Text {
                    content_type: "application/xml".into(),
                    data: body.unwrap_or(DEFAULT_PROPERTIES).into(),
                };
                return Ok(out);
            }
            "Service_SetProperties" => {
                let update = String::from_utf8_lossy(&input.raw);
                if !update.contains("<StorageServiceProperties") {
                    return Ok(error(
                        method,
                        400,
                        "InvalidXmlDocument",
                        "XML specified is not syntactically valid.",
                    ));
                }
                let id = account.to_ascii_lowercase();
                let stored = self.host.state.get(PROPERTIES, sb, &id);
                let previous = stored.as_ref().and_then(Value::as_str);
                let merged = merge_properties(previous.unwrap_or(DEFAULT_PROPERTIES), &update);
                self.host.state.put(PROPERTIES, sb, &id, json!(merged));
                return Ok(OpOutput::empty(202));
            }
            "Service_GetStatistics" => {
                return Ok(xml(200, "<StorageServiceStats><GeoReplication><Status>live</Status><LastSyncTime /></GeoReplication></StorageServiceStats>".into()));
            }
            "Queue_Create" => {
                if !valid_name(&name) {
                    return Ok(error(
                        method,
                        400,
                        "InvalidResourceName",
                        "The specifed resource name contains invalid characters.",
                    ));
                }
                let meta = Value::Object(metadata(input));
                if let Some(c) = self.queues.config(sb, &k) {
                    return Ok(if c.meta["metadata"] == meta {
                        OpOutput::empty(204)
                    } else {
                        error(
                            method,
                            409,
                            "QueueAlreadyExists",
                            "The specified queue already exists.",
                        )
                    });
                }
                let config = Config {
                    visibility: 0,
                    // Messages expire by their own time-to-live.
                    retention: 3_153_600_000,
                    meta: json!({"metadata": meta, "acl": []}),
                    ..Config::default()
                };
                self.queues
                    .create(sb, &k, config)
                    .map_err(|e| CloudError::internal(format!("{e:?}")))?;
                return Ok(OpOutput::empty(201));
            }
            _ => {}
        }
        let Some(cfg) = self.queues.config(sb, &k) else {
            return Ok(error(
                method,
                404,
                "QueueNotFound",
                "The specified queue does not exist.",
            ));
        };
        let internal = |e: QueueError| CloudError::internal(format!("{e:?}"));
        let out = match op {
            "Queue_Delete" => {
                self.queues.remove(sb, &k);
                OpOutput::empty(204)
            }
            "Queue_GetProperties" => {
                let count = self
                    .queues
                    .peek(sb, &k, usize::MAX)
                    .map_err(internal)?
                    .len()
                    + self
                        .queues
                        .stats(sb, &k)
                        .map(|s| s.in_flight + s.delayed)
                        .unwrap_or(0);
                let mut out = OpOutput::empty(200)
                    .with_header("x-ms-approximate-messages-count", count.to_string());
                for (n, v) in cfg.meta["metadata"].as_object().into_iter().flatten() {
                    out = out.with_header(format!("x-ms-meta-{n}"), v.as_str().unwrap_or_default());
                }
                out
            }
            "Queue_SetMetadata" => {
                let meta = Value::Object(metadata(input));
                self.queues
                    .configure(sb, &k, |c| c.meta["metadata"] = meta.clone())
                    .map_err(internal)?;
                OpOutput::empty(204)
            }
            "Queue_GetAccessPolicy" => {
                let ids = cfg.meta["acl"].as_str().unwrap_or("");
                xml(200, format!("<SignedIdentifiers>{ids}</SignedIdentifiers>"))
            }
            "Queue_SetAccessPolicy" => {
                let body = String::from_utf8_lossy(&input.raw);
                let Some(inner) = signed_identifiers(&body) else {
                    return Ok(error(
                        method,
                        400,
                        "InvalidXmlDocument",
                        "XML specified is not syntactically valid.",
                    ));
                };
                self.queues
                    .configure(sb, &k, |c| c.meta["acl"] = json!(inner))
                    .map_err(internal)?;
                OpOutput::empty(204)
            }
            "Messages_Enqueue" => {
                let body = String::from_utf8_lossy(&input.raw);
                let Some(text) = element(&body, "MessageText") else {
                    return Ok(error(
                        method,
                        400,
                        "InvalidXmlDocument",
                        "XML specified is not syntactically valid.",
                    ));
                };
                if text.len() > 64 * 1024 {
                    return Ok(error(
                        method,
                        400,
                        "RequestBodyTooLarge",
                        "The request body is too large and exceeds the maximum permissible limit.",
                    ));
                }
                let ttl = num("messagettl").unwrap_or(TTL);
                let delay = num("visibilitytimeout").unwrap_or(0).max(0) as u64;
                let id = self.host.ids.uuid().to_string();
                self.queues
                    .send(
                        sb,
                        &k,
                        NewMessage {
                            body: text,
                            meta: json!({"ttl": ttl}),
                            delay: Some(delay),
                            group: None,
                            dedup: None,
                            id: Some(id.clone()),
                        },
                    )
                    .map_err(internal)?;
                let now = self.host.clock.now();
                let expires = if ttl < 0 {
                    "Fri, 31 Dec 9999 23:59:59 GMT".to_string()
                } else {
                    rfc1123(now + time::Duration::seconds(ttl))
                };
                xml(
                    201,
                    format!(
                        "<QueueMessagesList><QueueMessage><MessageId>{id}</MessageId><InsertionTime>{}</InsertionTime><ExpirationTime>{expires}</ExpirationTime><PopReceipt>enq:{id}</PopReceipt><TimeNextVisible>{}</TimeNextVisible></QueueMessage></QueueMessagesList>",
                        rfc1123(now),
                        rfc1123(now + time::Duration::seconds(delay as i64))
                    ),
                )
            }
            "Messages_Dequeue" => {
                let n = num("numofmessages").unwrap_or(1);
                if !(1..=32).contains(&n) {
                    return Ok(error(
                        method,
                        400,
                        "OutOfRangeQueryParameterValue",
                        "One of the query parameters specified in the request URI is outside the permissible range.",
                    ));
                }
                let vis = num("visibilitytimeout").unwrap_or(30).max(0) as u64;
                let mut out = String::from("<QueueMessagesList>");
                for m in self
                    .queues
                    .receive(sb, &k, n as usize, Some(vis))
                    .map_err(internal)?
                {
                    if self.expired(&m) {
                        let _ = self.queues.delete_id(sb, &k, &m.id);
                        continue;
                    }
                    out += &self.message_xml(&m, true);
                }
                xml(200, out + "</QueueMessagesList>")
            }
            "Messages_Peek" => {
                let n = num("numofmessages").unwrap_or(1).clamp(1, 32) as usize;
                let mut out = String::from("<QueueMessagesList>");
                let live = self
                    .queues
                    .peek(sb, &k, usize::MAX)
                    .map_err(internal)?
                    .into_iter()
                    .filter(|m| !self.expired(m))
                    .take(n);
                for m in live {
                    out += &self.message_xml(&m, false);
                }
                xml(200, out + "</QueueMessagesList>")
            }
            "Messages_Clear" => {
                self.queues.purge(sb, &k).map_err(internal)?;
                OpOutput::empty(204)
            }
            "MessageId_Delete" | "MessageId_Update" => {
                return self.message_op(sb, op, &k, input, method);
            }
            _ => return Err(CloudError::not_implemented("queue", op)),
        };
        Ok(out)
    }

    fn message_op(
        &self,
        sb: &SandboxId,
        op: &str,
        k: &str,
        input: &OpInput,
        method: &str,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("messageid").unwrap_or_default();
        let receipt = input.query("popreceipt").unwrap_or_default();
        let not_found = || {
            error(
                method,
                404,
                "MessageNotFound",
                "The specified message does not exist.",
            )
        };
        let mismatch = || {
            error(
                method,
                400,
                "PopReceiptMismatch",
                "The specified pop receipt did not match the pop receipt for a dequeued message.",
            )
        };
        // A receipt from Put Message is good until the message is first dequeued.
        if receipt.strip_prefix("enq:") == Some(id) {
            return match op {
                "MessageId_Delete" => Ok(if self.queues.delete_id(sb, k, id).unwrap_or(false) {
                    OpOutput::empty(204)
                } else {
                    not_found()
                }),
                _ => Ok(mismatch()),
            };
        }
        if !receipt.starts_with(&format!("{id}:")) {
            return Ok(mismatch());
        }
        if op == "MessageId_Delete" {
            return Ok(match self.queues.delete(sb, k, receipt) {
                Ok(true) => OpOutput::empty(204),
                _ => not_found(),
            });
        }
        let vis = input
            .query("visibilitytimeout")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let text = element(&String::from_utf8_lossy(&input.raw), "MessageText");
        if let Some(t) = text {
            let _ = self.queues.update(sb, k, receipt, |m| m.body = t.clone());
        }
        match self.queues.change_visibility(sb, k, receipt, vis) {
            Ok(m) => Ok(OpOutput::empty(204)
                .with_header("x-ms-popreceipt", m.receipt.unwrap_or_default())
                .with_header("x-ms-time-next-visible", rfc1123(m.visible_at))),
            Err(_) => Ok(mismatch()),
        }
    }

    fn list(&self, sb: &SandboxId, account: &str, input: &OpInput) -> OpOutput {
        let prefix = input.query("prefix").unwrap_or_default();
        let marker = input.query("marker").unwrap_or_default();
        let max = input
            .query("maxresults")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(5000);
        let with_meta = input
            .query("include")
            .is_some_and(|i| i.contains("metadata"));
        let base = format!("azure-queue/{account}/");
        let mut names: Vec<(String, Config)> = self
            .queues
            .list(sb, &base)
            .into_iter()
            .filter_map(|(k, c)| Some((k.strip_prefix(&base)?.to_string(), c)))
            .filter(|(n, _)| n.starts_with(prefix) && n.as_str() >= marker)
            .collect();
        names.sort_by(|a, b| a.0.cmp(&b.0));
        let next = names.get(max).map(|(n, _)| n.clone());
        let mut s = format!(
            "<EnumerationResults ServiceEndpoint=\"https://{account}.queue.core.windows.net/\"><Prefix>{}</Prefix><MaxResults>{max}</MaxResults><Queues>",
            esc(prefix)
        );
        for (n, c) in names.iter().take(max) {
            s += &format!("<Queue><Name>{}</Name>", esc(n));
            if with_meta {
                s += "<Metadata>";
                for (k, v) in c.meta["metadata"].as_object().into_iter().flatten() {
                    s += &format!("<{k}>{}</{k}>", esc(v.as_str().unwrap_or_default()));
                }
                s += "</Metadata>";
            }
            s += "</Queue>";
        }
        s += &format!(
            "</Queues><NextMarker>{}</NextMarker></EnumerationResults>",
            next.map(|n| esc(&n)).unwrap_or_default()
        );
        xml(200, s)
    }
}

static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Queues {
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
        Some(self)
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        // Writes read records and write them back, so they take turns; reads do not.
        let _turn = (!matches!(input.method.as_str(), "GET" | "HEAD")).then(|| {
            TURN.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        });
        let mut out = self.handle(ctx, meta.name, &input)?;
        out.headers.push(("x-ms-version".into(), VERSION.into()));
        Ok(out)
    }
}

impl Inspector for Queues {
    fn containers(&self, sb: &SandboxId) -> Vec<Container> {
        self.queues
            .list(sb, "azure-queue/")
            .into_iter()
            .map(|(key, _)| {
                let name = key.rsplit('/').next().unwrap_or(&key).to_string();
                Container::new(
                    Some(CloudId::AZURE),
                    "queue",
                    ContainerKind::Queue,
                    name,
                    key,
                )
            })
            .collect()
    }

    fn messages(&self, sb: &SandboxId, id: &str, limit: usize) -> Vec<InspectedMessage> {
        self.queues.inspect(sb, id, limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_text_round_trips() {
        let s = "a<b> & \"c\" 'd' é";
        assert_eq!(unesc(&esc(s)), s);
        assert_eq!(unesc("&#65;&#x42;"), "AB");
        assert_eq!(
            element(
                "<QueueMessage><MessageText>x &amp; y</MessageText></QueueMessage>",
                "MessageText"
            ),
            Some("x & y".into())
        );
        assert!(valid_name("my-queue1") && !valid_name("My") && !valid_name("a--b"));
    }
}
