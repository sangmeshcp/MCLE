//! Archives keep the events a bus receives; a replay sends them through the bus's rules again.

use crate::bus::{bus_name, check_pattern, scope};
use crate::{Events, TURN};
use mcle_engine_pubsub::filter;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, RequestContext, Scope, Store};
use serde_json::{json, Value};
use std::time::Duration;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

/// How long a replay is `STARTING`, during which it can be cancelled.
const START_DELAY: Duration = Duration::from_millis(500);

const OPS: [&str; 9] = [
    "CreateArchive",
    "DescribeArchive",
    "UpdateArchive",
    "DeleteArchive",
    "ListArchives",
    "StartReplay",
    "DescribeReplay",
    "CancelReplay",
    "ListReplays",
];

pub(crate) fn handles(op: &str) -> bool {
    OPS.contains(&op)
}

fn invalid(msg: &str) -> CloudError {
    CloudError::invalid(msg).with_code("ValidationException")
}

fn not_found(msg: String) -> CloudError {
    CloudError::not_found(msg).with_code("ResourceNotFoundException")
}

fn exists(msg: String) -> CloudError {
    CloudError::new(ErrorKind::Conflict, msg).with_code("ResourceAlreadyExistsException")
}

fn key(ctx: &RequestContext, name: &str) -> String {
    let (account, region) = scope(ctx);
    format!("{account}/{region}/{name}")
}

fn arn(ctx: &RequestContext, kind: &str, name: &str) -> String {
    let (account, region) = scope(ctx);
    format!("arn:aws:events:{region}:{account}:{kind}/{name}")
}

fn valid_name(name: &str, max: usize) -> bool {
    (1..=max).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

fn timestamp(v: &Value) -> Option<i64> {
    v.as_f64()
        .map(|n| n as i64)
        .or_else(|| v.as_str()?.parse::<f64>().ok().map(|n| n as i64))
}

/// Records by name, filtered and paged by `NextToken` and `Limit`.
fn listing(input: &OpInput, mut all: Vec<Value>, name: &str, member: &str) -> Value {
    let b = &input.body;
    let prefix = b["NamePrefix"].as_str().unwrap_or_default();
    all.retain(|r| {
        r[name].as_str().is_some_and(|n| n.starts_with(prefix))
            && ["State", "EventSourceArn"]
                .iter()
                .all(|f| b[*f].is_null() || r[*f] == b[*f])
    });
    let after = b["NextToken"].as_str().unwrap_or_default();
    all.retain(|r| r[name].as_str().is_some_and(|n| n > after));
    all.sort_by(|a, b| a[name].as_str().cmp(&b[name].as_str()));
    let limit = b["Limit"].as_u64().unwrap_or(100).clamp(1, 100) as usize;
    let more = all.len() > limit;
    all.truncate(limit);
    let mut out = json!({ member: all });
    if more {
        out["NextToken"] = out[member][limit - 1][name].clone();
    }
    out
}

impl Events {
    fn archives(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), "aws-events-archives")
    }

    /// The events of one archive, keyed `{archive key}/{sequence}`.
    fn archived(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), "aws-events-archived")
    }

    fn replays(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), "aws-events-replays")
    }

    fn now(&self) -> i64 {
        self.host.clock.now().unix_timestamp()
    }

    /// Keeps `event`, received by `bus`, in every archive of that bus whose pattern it matches.
    pub(crate) fn archive(&self, ctx: &RequestContext, bus: &str, event: &Value) {
        for (k, a) in self.archives().list(&ctx.sandbox, &key(ctx, "")) {
            if bus_name(a["EventSourceArn"].as_str()) != bus {
                continue;
            }
            let pattern = a["EventPattern"]
                .as_str()
                .and_then(|p| serde_json::from_str::<Value>(p).ok());
            if pattern.is_some_and(|p| !filter::matches(&p, event)) {
                continue;
            }
            let id = event["id"].as_str().unwrap_or_default();
            // Nothing can be done for an event the store refuses: PutEvents has accepted it.
            let _ = self
                .archived()
                .put(&ctx.sandbox, &format!("{k}/{id}"), event);
        }
    }

    /// The archive's events still within its retention, oldest first; expired ones are removed.
    fn events_of(&self, ctx: &RequestContext, archive: &Value) -> Vec<Value> {
        let name = archive["ArchiveName"].as_str().unwrap_or_default();
        let days = archive["RetentionDays"].as_i64().unwrap_or(0);
        let oldest = self.now() - days * 86_400;
        let store = self.archived();
        let mut kept = Vec::new();
        for (k, e) in store.list(&ctx.sandbox, &format!("{}/", key(ctx, name))) {
            let at = event_time(&e);
            if days > 0 && at < oldest {
                store.delete(&ctx.sandbox, &k);
            } else {
                kept.push(e);
            }
        }
        kept.sort_by_key(event_time);
        kept
    }

    fn find_archive(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        self.archives()
            .get(&ctx.sandbox, &key(ctx, name))
            .ok_or_else(|| not_found(format!("Archive {name} does not exist.")))
    }

    fn describe_archive(&self, ctx: &RequestContext, mut a: Value) -> Value {
        let events = self.events_of(ctx, &a);
        a["EventCount"] = json!(events.len());
        a["SizeBytes"] = json!(events.iter().map(|e| e.to_string().len()).sum::<usize>());
        a["State"] = json!("ENABLED");
        a
    }

    fn find_replay(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        self.replays()
            .get(&ctx.sandbox, &key(ctx, name))
            .ok_or_else(|| not_found(format!("Replay {name} does not exist.")))
    }

    fn settings(b: &Value, a: &mut Value) -> Result<(), CloudError> {
        if !b["KmsKeyIdentifier"].is_null() {
            return Err(invalid("MCLE does not encrypt archives with KMS keys"));
        }
        if let Some(p) = b["EventPattern"].as_str() {
            if !p.is_empty() {
                check_pattern(p)?;
            }
            a["EventPattern"] = json!(p);
        }
        if let Some(d) = b["Description"].as_str() {
            a["Description"] = json!(d);
        }
        if !b["RetentionDays"].is_null() {
            a["RetentionDays"] = json!(b["RetentionDays"]
                .as_u64()
                .ok_or_else(|| invalid("RetentionDays must not be negative"))?);
        }
        Ok(())
    }

    pub(crate) fn archive_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let b = &input.body;
        let name = b["ArchiveName"].as_str().unwrap_or_default();
        let replay = b["ReplayName"].as_str().unwrap_or_default();
        let summary = |a: &Value| {
            json!({
                "ArchiveArn": a["ArchiveArn"], "State": "ENABLED",
                "CreationTime": a["CreationTime"],
            })
        };
        Ok(match op {
            "CreateArchive" => {
                if !valid_name(name, 48) {
                    return Err(invalid("ArchiveName is not valid"));
                }
                let source = b["EventSourceArn"].as_str().unwrap_or_default();
                let bus = bus_name(Some(source));
                if source != arn(ctx, "event-bus", bus) {
                    return Err(not_found(format!("Event bus {source} does not exist.")));
                }
                self.find_bus(ctx, bus)?;
                let mut a = json!({
                    "ArchiveName": name,
                    "ArchiveArn": arn(ctx, "archive", name),
                    "EventSourceArn": source,
                    "RetentionDays": 0,
                    "CreationTime": self.now(),
                });
                Self::settings(b, &mut a)?;
                if !self
                    .archives()
                    .insert_new(&ctx.sandbox, &key(ctx, name), &a)?
                {
                    return Err(exists(format!("Archive {name} already exists.")));
                }
                summary(&a)
            }
            "UpdateArchive" => {
                let mut a = self.find_archive(ctx, name)?;
                Self::settings(b, &mut a)?;
                self.archives().put(&ctx.sandbox, &key(ctx, name), &a)?;
                summary(&a)
            }
            "DescribeArchive" => self.describe_archive(ctx, self.find_archive(ctx, name)?),
            "DeleteArchive" => {
                self.find_archive(ctx, name)?;
                self.archives().delete(&ctx.sandbox, &key(ctx, name));
                let store = self.archived();
                for (k, _) in store.list(&ctx.sandbox, &format!("{}/", key(ctx, name))) {
                    store.delete(&ctx.sandbox, &k);
                }
                json!({})
            }
            "ListArchives" => {
                let all = self
                    .archives()
                    .list(&ctx.sandbox, &key(ctx, ""))
                    .into_iter()
                    .map(|(_, a)| {
                        let mut a = self.describe_archive(ctx, a);
                        if let Some(o) = a.as_object_mut() {
                            o.remove("ArchiveArn");
                            o.remove("Description");
                            o.remove("EventPattern");
                        }
                        a
                    })
                    .collect();
                listing(input, all, "ArchiveName", "Archives")
            }
            "DescribeReplay" => self.find_replay(ctx, replay)?,
            "ListReplays" => {
                let all = self
                    .replays()
                    .list(&ctx.sandbox, &key(ctx, ""))
                    .into_iter()
                    .map(|(_, mut r)| {
                        if let Some(o) = r.as_object_mut() {
                            o.remove("ReplayArn");
                            o.remove("Description");
                            o.remove("Destination");
                        }
                        r
                    })
                    .collect();
                listing(input, all, "ReplayName", "Replays")
            }
            "CancelReplay" => {
                let mut r = self.find_replay(ctx, replay)?;
                if !matches!(r["State"].as_str(), Some("STARTING" | "RUNNING")) {
                    return Err(CloudError::new(
                        ErrorKind::InvalidArgument,
                        format!("Replay {replay} is not in a state that can be cancelled."),
                    )
                    .with_code("IllegalStatusException"));
                }
                r["State"] = json!("CANCELLED");
                r["ReplayEndTime"] = json!(self.now());
                self.replays().put(&ctx.sandbox, &key(ctx, replay), &r)?;
                json!({"ReplayArn": r["ReplayArn"], "State": "CANCELLING"})
            }
            "StartReplay" => self.start_replay(ctx, b)?,
            _ => return Err(CloudError::not_implemented("events", op)),
        })
    }

    fn start_replay(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let name = b["ReplayName"].as_str().unwrap_or_default();
        if !valid_name(name, 64) {
            return Err(invalid("ReplayName is not valid"));
        }
        let source = b["EventSourceArn"].as_str().unwrap_or_default();
        let archive_name = source.rsplit_once(":archive/").map_or("", |(_, n)| n);
        let archive = self.find_archive(ctx, archive_name)?;
        if archive["ArchiveArn"] != source {
            return Err(not_found(format!("Archive {source} does not exist.")));
        }
        let destination = b["Destination"]["Arn"].as_str().unwrap_or_default();
        if archive["EventSourceArn"] != destination {
            return Err(invalid(
                "Destination.Arn must be the event bus the archive was created from",
            ));
        }
        let (Some(from), Some(to)) = (
            timestamp(&b["EventStartTime"]),
            timestamp(&b["EventEndTime"]),
        ) else {
            return Err(invalid("EventStartTime and EventEndTime are required"));
        };
        if from >= to {
            return Err(invalid("EventEndTime must be after EventStartTime"));
        }
        let Some(runtime) = tokio::runtime::Handle::try_current().ok() else {
            return Err(CloudError::internal("no runtime for the replay"));
        };
        let now = self.now();
        let record = json!({
            "ReplayName": name,
            "ReplayArn": arn(ctx, "replay", name),
            "Description": b["Description"],
            "State": "STARTING",
            "EventSourceArn": source,
            "Destination": b["Destination"],
            "EventStartTime": from,
            "EventEndTime": to,
            "ReplayStartTime": now,
        });
        if !self
            .replays()
            .insert_new(&ctx.sandbox, &key(ctx, name), &record)?
        {
            return Err(exists(format!("Replay {name} already exists.")));
        }
        let (me, ctx, name) = (self.me.get().cloned(), ctx.clone(), name.to_string());
        let arn = record["ReplayArn"].clone();
        runtime.spawn(async move {
            tokio::time::sleep(START_DELAY).await;
            if let Some(events) = me.and_then(|m| m.upgrade()) {
                events.run_replay(&ctx, &name, &archive);
            }
        });
        Ok(json!({"ReplayArn": arn, "State": "STARTING", "ReplayStartTime": now}))
    }

    fn run_replay(&self, ctx: &RequestContext, name: &str, archive: &Value) {
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Ok(mut record) = self.find_replay(ctx, name) else {
            return;
        };
        if record["State"] != "STARTING" {
            return;
        }
        let from = record["EventStartTime"].as_i64().unwrap_or(0);
        let to = record["EventEndTime"].as_i64().unwrap_or(0);
        let bus = bus_name(record["Destination"]["Arn"].as_str()).to_string();
        let only: Option<Vec<String>> = record["Destination"]["FilterArns"].as_array().map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        });
        let (account, region) = scope(ctx);
        let mut there = ctx.clone();
        there.scope = Scope::Aws { account, region };
        let rules = self.generic.engine().list(&ctx.sandbox, "rule", "");
        for mut event in self.events_of(ctx, archive) {
            let at = event_time(&event);
            if at < from || at >= to {
                continue;
            }
            event["replay-name"] = json!(name);
            let id = self.host.ids.uuid().to_string();
            self.route(&there, &rules, &bus, &event, only.as_deref(), &id);
            record["EventLastReplayedTime"] = json!(at);
        }
        record["State"] = json!("COMPLETED");
        record["ReplayEndTime"] = json!(self.now());
        let _ = self.replays().put(&ctx.sandbox, &key(ctx, name), &record);
    }
}

fn event_time(event: &Value) -> i64 {
    event["time"]
        .as_str()
        .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
        .map_or(0, OffsetDateTime::unix_timestamp)
}
