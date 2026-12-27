use crate::{bad, view, EventNotifications, DESTINATION};
use mcle_cloud_ibm::records::{conflict, Kind};
use mcle_engine_pubsub::{relay, Push, Retry};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

pub(crate) static SOURCE: Kind = Kind::new("en.source", "Source");
pub(crate) static TOPIC: Kind = Kind::new("en.topic", "Topic");
pub(crate) static SUBSCRIPTION: Kind = Kind::new("en.subscription", "Subscription");

fn page(name: &str, items: Vec<Value>) -> Value {
    json!({"total_count": items.len(), "offset": 0, "limit": 10, name: items})
}

/// A value in the notification at an EN filter path: `$.notification_event_info.event_type`
/// is the event's `type`, other `notification_event_info` fields are its attributes, and
/// `$.notification.…` reads its `data`.
fn lookup<'a>(n: &'a Value, path: &str) -> Option<&'a Value> {
    let path = path.trim();
    if let Some(rest) = path.strip_prefix("$.notification_event_info.") {
        return match rest {
            "event_type" => n.get("type"),
            k => n.get(k),
        };
    }
    let rest = path.strip_prefix("$.notification.")?;
    rest.split('.')
        .try_fold(&n["data"], |v, k| match k.split_once('[') {
            Some((k, i)) => {
                let i: usize = i.trim_end_matches(']').parse().ok()?;
                v.get(k)?.get(i)
            }
            None => v.get(k),
        })
}

fn literal(s: &str) -> Value {
    let s = s.trim();
    match s.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        Some(q) => json!(q),
        None => serde_json::from_str(s).unwrap_or(json!(s)),
    }
}

/// Filters such as `$.notification_event_info.event_type == 'cert'`, joined by `&&` and `||`;
/// an empty filter or `$.*` matches everything.
pub(crate) fn matches(filter: &str, n: &Value) -> bool {
    let f = filter.trim();
    if f.is_empty() || f == "$.*" {
        return true;
    }
    f.split("||").any(|alt| {
        alt.split("&&").all(|cond| {
            for op in ["==", "!=", "<=", ">=", "<", ">"] {
                if let Some((path, want)) = cond.split_once(op) {
                    let got = lookup(n, path);
                    let want = literal(want);
                    let num = |v: &Value| v.as_f64();
                    let cmp = got.and_then(num).zip(num(&want));
                    return match op {
                        "==" => got == Some(&want),
                        "!=" => got != Some(&want),
                        "<=" => cmp.is_some_and(|(a, b)| a <= b),
                        ">=" => cmp.is_some_and(|(a, b)| a >= b),
                        "<" => cmp.is_some_and(|(a, b)| a < b),
                        _ => cmp.is_some_and(|(a, b)| a > b),
                    };
                }
            }
            lookup(n, cond).is_some_and(|v| !v.is_null())
        })
    })
}

impl EventNotifications {
    fn named(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        guid: &str,
        body: &Value,
    ) -> Result<String, CloudError> {
        let name = body["name"]
            .as_str()
            .filter(|n| !n.is_empty())
            .ok_or_else(|| bad("name is required"))?;
        if self
            .records
            .children(ctx, kind, "/_instance", guid)
            .iter()
            .any(|d| d["name"] == name)
        {
            return Err(conflict(format!(
                "A {} named {name} already exists",
                kind.noun.to_lowercase()
            )));
        }
        Ok(name.to_string())
    }

    fn sources_view(&self, ctx: &RequestContext, guid: &str, sources: &Value) -> Vec<Value> {
        sources
            .as_array()
            .into_iter()
            .flatten()
            .map(|s| {
                let id = s["id"].as_str().unwrap_or_default();
                let name = self
                    .records
                    .find(ctx, &SOURCE, &format!("{guid}/{id}"))
                    .map(|r| r["name"].clone())
                    .unwrap_or(json!(id));
                json!({"id": id, "name": name, "rules": s["rules"]})
            })
            .collect()
    }

    fn topic_view(&self, ctx: &RequestContext, guid: &str, t: &Value) -> Value {
        let id = t["id"].as_str().unwrap_or_default();
        let subs: Vec<Value> = self
            .records
            .children(ctx, &SUBSCRIPTION, "/_instance", guid)
            .into_iter()
            .filter(|s| s["topic_id"] == id)
            .map(|s| {
                let mut item = view(&s);
                if let Some(o) = item.as_object_mut() {
                    o.retain(|k, _| k != "attributes" && k != "created_at");
                }
                item
            })
            .collect();
        let sources = self.sources_view(ctx, guid, &t["sources"]);
        let mut v = view(t);
        v["source_count"] = json!(sources.len());
        v["sources"] = json!(sources);
        v["subscription_count"] = json!(subs.len());
        v["subscriptions"] = json!(subs);
        v
    }

    fn check_sources(
        &self,
        ctx: &RequestContext,
        guid: &str,
        sources: &Value,
    ) -> Result<(), CloudError> {
        for s in sources.as_array().into_iter().flatten() {
            let id = s["id"].as_str().unwrap_or_default();
            if self
                .records
                .find(ctx, &SOURCE, &format!("{guid}/{id}"))
                .is_none()
            {
                return Err(bad(format!("source {id} does not exist")));
            }
        }
        Ok(())
    }

    pub(crate) fn messaging(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        guid: &str,
        op: &str,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("id").unwrap_or_default();
        let key = format!("{guid}/{id}");
        let body = &input.body;
        match op {
            "create_sources" => {
                let name = self.named(ctx, &SOURCE, guid, body)?;
                let id = format!("{}:api", self.records.uuid());
                let now = self.records.now();
                let s = json!({
                    "id": id, "name": name, "type": "api",
                    "description": body["description"].as_str().unwrap_or_default(),
                    "enabled": body["enabled"].as_bool().unwrap_or(true),
                    "created_at": now, "updated_at": now, "_instance": guid,
                });
                self.records
                    .create(ctx, &SOURCE, &format!("{guid}/{id}"), s.clone())?;
                Ok(OpOutput::json_status(201, view(&s)))
            }
            "list_sources" => {
                let items = self
                    .records
                    .children(ctx, &SOURCE, "/_instance", guid)
                    .iter()
                    .map(view)
                    .collect();
                Ok(OpOutput::json(page("sources", items)))
            }
            "get_source" => Ok(OpOutput::json(view(&self.records.get(ctx, &SOURCE, &key)?))),
            "update_source" => {
                let now = self.records.now();
                let (s, ()) = self.records.modify(ctx, &SOURCE, &key, |s| {
                    for k in ["name", "description", "enabled"] {
                        if let Some(v) = body.get(k).filter(|v| !v.is_null()) {
                            s[k] = v.clone();
                        }
                    }
                    s["updated_at"] = json!(now);
                    Ok(())
                })?;
                Ok(OpOutput::json(view(&s)))
            }
            "delete_source" => {
                self.records.delete(ctx, &SOURCE, &key)?;
                Ok(OpOutput::empty(204))
            }
            "create_topic" => {
                let name = self.named(ctx, &TOPIC, guid, body)?;
                self.check_sources(ctx, guid, &body["sources"])?;
                let id = self.records.uuid();
                let now = self.records.now();
                let t = json!({
                    "id": id, "name": name,
                    "description": body["description"].as_str().unwrap_or_default(),
                    "sources": body["sources"].as_array().cloned().unwrap_or_default(),
                    "created_at": now, "updated_at": now, "_instance": guid,
                });
                self.records
                    .create(ctx, &TOPIC, &format!("{guid}/{id}"), t.clone())?;
                Ok(OpOutput::json_status(
                    201,
                    json!({"id": id, "name": name, "description": t["description"], "created_at": now}),
                ))
            }
            "list_topics" => {
                let items = self
                    .records
                    .children(ctx, &TOPIC, "/_instance", guid)
                    .iter()
                    .map(|t| {
                        let v = self.topic_view(ctx, guid, t);
                        json!({"id": v["id"], "name": v["name"], "description": v["description"],
                               "source_count": v["source_count"], "sources": v["sources"],
                               "subscription_count": v["subscription_count"], "updated_at": v["updated_at"]})
                    })
                    .collect();
                Ok(OpOutput::json(page("topics", items)))
            }
            "get_topic" => {
                let t = self.records.get(ctx, &TOPIC, &key)?;
                Ok(OpOutput::json(self.topic_view(ctx, guid, &t)))
            }
            "replace_topic" => {
                self.check_sources(ctx, guid, &body["sources"])?;
                let now = self.records.now();
                let (t, ()) = self.records.modify(ctx, &TOPIC, &key, |t| {
                    for k in ["name", "description", "sources"] {
                        if let Some(v) = body.get(k).filter(|v| !v.is_null()) {
                            t[k] = v.clone();
                        }
                    }
                    t["updated_at"] = json!(now);
                    Ok(())
                })?;
                Ok(OpOutput::json(self.topic_view(ctx, guid, &t)))
            }
            "delete_topic" => {
                let has_subs = self
                    .records
                    .children(ctx, &SUBSCRIPTION, "/_instance", guid)
                    .iter()
                    .any(|s| s["topic_id"] == id);
                if has_subs {
                    return Err(conflict("The topic has subscriptions; delete them first"));
                }
                self.records.delete(ctx, &TOPIC, &key)?;
                Ok(OpOutput::empty(204))
            }
            "create_subscription" => {
                let name = self.named(ctx, &SUBSCRIPTION, guid, body)?;
                let tid = body["topic_id"].as_str().unwrap_or_default();
                let did = body["destination_id"].as_str().unwrap_or_default();
                let topic = self.records.get(ctx, &TOPIC, &format!("{guid}/{tid}"))?;
                let dest = self
                    .records
                    .get(ctx, &DESTINATION, &format!("{guid}/{did}"))?;
                let id = self.records.uuid();
                let now = self.records.now();
                let s = json!({
                    "id": id, "name": name,
                    "description": body["description"].as_str().unwrap_or_default(),
                    "topic_id": tid, "topic_name": topic["name"],
                    "destination_id": did, "destination_name": dest["name"],
                    "destination_type": dest["type"],
                    "attributes": body.get("attributes").cloned().unwrap_or(json!({})),
                    "created_at": now, "updated_at": now, "_instance": guid,
                });
                self.records
                    .create(ctx, &SUBSCRIPTION, &format!("{guid}/{id}"), s.clone())?;
                Ok(OpOutput::json_status(201, view(&s)))
            }
            "list_subscriptions" => {
                let items = self
                    .records
                    .children(ctx, &SUBSCRIPTION, "/_instance", guid)
                    .iter()
                    .map(view)
                    .collect();
                Ok(OpOutput::json(page("subscriptions", items)))
            }
            "get_subscription" => Ok(OpOutput::json(view(&self.records.get(
                ctx,
                &SUBSCRIPTION,
                &key,
            )?))),
            "update_subscription" => {
                let now = self.records.now();
                let (s, ()) = self.records.modify(ctx, &SUBSCRIPTION, &key, |s| {
                    for k in ["name", "description", "attributes"] {
                        if let Some(v) = body.get(k).filter(|v| !v.is_null()) {
                            s[k] = v.clone();
                        }
                    }
                    s["updated_at"] = json!(now);
                    Ok(())
                })?;
                Ok(OpOutput::json(view(&s)))
            }
            "delete_subscription" => {
                self.records.delete(ctx, &SUBSCRIPTION, &key)?;
                Ok(OpOutput::empty(204))
            }
            "send_notifications" => self.send(ctx, guid, body),
            _ => Err(CloudError::not_implemented("eventnotifications", op)),
        }
    }

    /// Queues `body` for delivery to a webhook destination; other destination types are not sent.
    pub(crate) fn push_webhook(&self, ctx: &RequestContext, d: &Value, body: String) {
        if d["type"] != "webhook" {
            return;
        }
        let p = &d["config"]["params"];
        let mut headers = vec![("content-type".to_string(), "application/json".to_string())];
        for (k, v) in p["custom_headers"].as_object().into_iter().flatten() {
            headers.push((k.to_lowercase(), v.as_str().unwrap_or_default().to_string()));
        }
        // A function's public URL does not resolve here, so Code Engine is asked directly.
        let url = p["url"].as_str().unwrap_or_default();
        if let Some(function) = function_host(url) {
            relay::send(
                &self.host,
                ctx,
                &ctx.scope,
                "ibm:codeengine:Invoke",
                url,
                json!({"host": function, "body": body}),
            );
            return;
        }
        self.pusher.push(
            &ctx.sandbox,
            Push {
                method: p["verb"].as_str().unwrap_or("post").to_uppercase(),
                url: p["url"].as_str().unwrap_or_default().to_string(),
                headers,
                body,
            },
            Retry::default(),
        );
    }

    /// Routes a notification from its source through each topic whose rules match it to the
    /// topic's webhook destinations; other destination types are accepted and not sent.
    fn send(&self, ctx: &RequestContext, guid: &str, n: &Value) -> Result<OpOutput, CloudError> {
        for f in ["id", "source", "type", "specversion"] {
            if n[f].as_str().is_none_or(str::is_empty) {
                return Err(bad(format!("{f} is required")));
            }
        }
        let source = n["ibmensourceid"]
            .as_str()
            .or(n["source"].as_str())
            .unwrap_or_default();
        let src = self
            .records
            .find(ctx, &SOURCE, &format!("{guid}/{source}"))
            .ok_or_else(|| bad(format!("source {source} does not exist")))?;
        if src["enabled"] == false {
            return Err(bad(format!("source {source} is disabled")));
        }
        let topics: Vec<Value> = self
            .records
            .children(ctx, &TOPIC, "/_instance", guid)
            .into_iter()
            .filter(|t| {
                t["sources"].as_array().into_iter().flatten().any(|s| {
                    s["id"] == source
                        && s["rules"].as_array().into_iter().flatten().any(|r| {
                            r["enabled"] != false
                                && matches(r["event_type_filter"].as_str().unwrap_or(""), n)
                                && matches(r["notification_filter"].as_str().unwrap_or(""), n)
                        })
                })
            })
            .collect();
        let subs = self
            .records
            .children(ctx, &SUBSCRIPTION, "/_instance", guid);
        for t in &topics {
            for s in subs.iter().filter(|s| s["topic_id"] == t["id"]) {
                let did = s["destination_id"].as_str().unwrap_or_default();
                let Some(d) = self
                    .records
                    .find(ctx, &DESTINATION, &format!("{guid}/{did}"))
                else {
                    continue;
                };
                self.push_webhook(ctx, &d, n.to_string());
            }
        }
        Ok(OpOutput::json_status(
            202,
            json!({"request_id": self.records.uuid(), "id": n["id"], "source": n["source"], "specversion": n["specversion"]}),
        ))
    }
}

/// The host of `url` when it is a Code Engine application or function URL.
fn function_host(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    let host = rest.split(['/', '?', '#']).next()?;
    host.ends_with(".codeengine.appdomain.cloud")
        .then_some(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters() {
        let n = json!({"type": "cert", "ibmenseverity": "HIGH", "data": {"findings": [{"sev": "MODERATE"}], "n": 3}});
        for (f, want) in [
            ("", true),
            ("$.*", true),
            ("$.notification_event_info.event_type == 'cert'", true),
            ("$.notification_event_info.event_type == 'other'", false),
            ("$.notification_event_info.ibmenseverity != 'LOW'", true),
            (
                "$.notification.findings[0].sev == 'MODERATE' && $.notification.n == 3",
                true,
            ),
            (
                "$.notification.n == 4 || $.notification_event_info.event_type == 'cert'",
                true,
            ),
        ] {
            assert_eq!(matches(f, &n), want, "{f}");
        }
    }
}
