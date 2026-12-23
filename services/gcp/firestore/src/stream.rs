//! `Listen` and `Write`, which only gRPC serves. Queries run as `runQuery` runs them and writes
//! apply as `commit` applies them. A listener re-reads its targets and sends the difference, so
//! it also sees resets and imports.

use crate::value::timestamp_key;
use crate::{gen, invalid, plan_of, render, timestamp, Db, Firestore, B64};
use base64::Engine as _;
use mcle_engine_kvdoc::{Key, Record};
use mcle_sdk::{CloudError, MessageSink, MessageSource, RequestContext, SandboxId, StreamOp};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::Duration;

pub(crate) static STREAMS: [StreamOp; 2] = [
    StreamOp {
        method: "google.firestore.v1.Firestore/Listen",
        op: gen::op::PROJECTS_DATABASES_DOCUMENTS_LISTEN,
    },
    StreamOp {
        method: "google.firestore.v1.Firestore/Write",
        op: gen::op::PROJECTS_DATABASES_DOCUMENTS_WRITE,
    },
];

const POLL: Duration = Duration::from_millis(100);
/// Targets one stream may hold.
const MAX_TARGETS: usize = 100;

enum Selector {
    Query { parent: String, query: Value },
    Documents(Vec<String>),
}

struct Target {
    selector: Selector,
    once: bool,
    /// Full name and update time of each document the client holds.
    sent: BTreeMap<String, String>,
    current: bool,
}

/// A proto3 JSON `int32` or `int64`.
fn number(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str()?.parse().ok())
}

fn full_name(db: &Db, r: &Record) -> String {
    match (&r.pk, &r.sk) {
        (Key::S(c), Some(Key::S(id))) => db.name(&format!("{c}/{id}")),
        _ => String::new(),
    }
}

impl Firestore {
    fn selected(
        &self,
        sb: &SandboxId,
        db: &Db,
        target: &Selector,
    ) -> Result<Vec<Record>, CloudError> {
        match target {
            Selector::Query { parent, query } => self.run(sb, db, parent, query),
            Selector::Documents(rels) => {
                let mut out = Vec::new();
                for rel in rels {
                    out.extend(self.get(sb, db, rel)?);
                }
                Ok(out)
            }
        }
    }

    fn target(&self, db: &Db, add: &Value) -> Result<Target, CloudError> {
        let selector = if let Some(query) = add.get("query") {
            let parent = db.rel(query["parent"].as_str().unwrap_or_default())?;
            Selector::Query {
                parent: parent.to_string(),
                query: query["structuredQuery"].clone(),
            }
        } else if let Some(documents) = add.get("documents") {
            let rels = documents["documents"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|n| db.rel(n.as_str().unwrap_or_default()).map(str::to_string))
                .collect::<Result<_, _>>()?;
            Selector::Documents(rels)
        } else {
            return Err(invalid("A target needs a query or documents."));
        };
        Ok(Target {
            selector,
            once: add["once"].as_bool().unwrap_or(false),
            sent: BTreeMap::new(),
            current: false,
        })
    }

    fn resume_point(&self) -> (String, String) {
        let now = self.host.clock.now();
        (
            timestamp(now),
            B64.encode(now.unix_timestamp_nanos().to_string()),
        )
    }

    /// Sends what changed for one target since it was last evaluated.
    async fn refresh(
        &self,
        sb: &SandboxId,
        db: &Db,
        id: i64,
        target: &mut Target,
        output: &mut dyn MessageSink,
    ) -> Result<bool, CloudError> {
        let records = self.selected(sb, db, &target.selector)?;
        let mask = match &target.selector {
            Selector::Query { query, .. } => query["select"]["fields"].as_array().map(|f| {
                f.iter()
                    .filter_map(|x| x["fieldPath"].as_str())
                    .filter(|p| *p != "__name__")
                    .map(crate::value::field_path)
                    .collect::<Vec<_>>()
            }),
            Selector::Documents(_) => None,
        };
        let mut now = BTreeMap::new();
        let mut changed = false;
        for r in &records {
            let name = full_name(db, r);
            let updated = r.doc["updateTime"].as_str().unwrap_or_default().to_string();
            let unchanged = target
                .sent
                .get(&name)
                .is_some_and(|t| timestamp_key(t) == timestamp_key(&updated));
            if !unchanged {
                changed = true;
                let document = render(db, r, mask.as_deref());
                output
                    .send(json!({"documentChange": {"document": document, "targetIds": [id]}}))
                    .await?;
            }
            now.insert(name, updated);
        }
        let (read_time, _) = self.resume_point();
        for name in target.sent.keys().filter(|n| !now.contains_key(*n)) {
            changed = true;
            // A document that still exists left the query; otherwise it was deleted.
            let kind = if self.get(sb, db, db.rel(name)?)?.is_some() {
                "documentRemove"
            } else {
                "documentDelete"
            };
            let mut message = json!({});
            message[kind] =
                json!({"document": name, "removedTargetIds": [id], "readTime": read_time});
            output.send(message).await?;
        }
        target.sent = now;
        Ok(changed)
    }

    /// Evaluates every target, marking new ones current, then closes the batch with the
    /// consistent point the client turns into a snapshot.
    async fn publish_changes(
        &self,
        sb: &SandboxId,
        db: &Db,
        targets: &mut BTreeMap<i64, Target>,
        output: &mut dyn MessageSink,
    ) -> Result<(), CloudError> {
        let mut changed = false;
        let mut done = Vec::new();
        for (id, target) in targets.iter_mut() {
            changed |= self.refresh(sb, db, *id, target, output).await?;
            if !target.current {
                target.current = true;
                changed = true;
                let (read_time, resume_token) = self.resume_point();
                output
                    .send(json!({"targetChange": {"targetChangeType": "CURRENT",
                        "targetIds": [id], "readTime": read_time, "resumeToken": resume_token}}))
                    .await?;
                if target.once {
                    done.push(*id);
                }
            }
        }
        if changed {
            let (read_time, resume_token) = self.resume_point();
            output
                .send(json!({"targetChange": {"readTime": read_time, "resumeToken": resume_token}}))
                .await?;
        }
        for id in done {
            targets.remove(&id);
            output
                .send(json!({"targetChange": {"targetChangeType": "REMOVE", "targetIds": [id]}}))
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn listen(
        &self,
        ctx: &RequestContext,
        input: &mut dyn MessageSource,
        output: &mut dyn MessageSink,
    ) -> Result<(), CloudError> {
        let sb = &ctx.sandbox;
        let mut db: Option<Db> = None;
        let mut targets: BTreeMap<i64, Target> = BTreeMap::new();
        let mut next_id = 1;
        let mut poll = tokio::time::interval(POLL);
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                message = input.recv() => {
                    let Some(message) = message else { return Ok(()) };
                    let message = message?;
                    if db.is_none() {
                        db = Some(Db::of(message["database"].as_str().unwrap_or_default())?);
                    }
                    let Some(db) = &db else { continue };
                    if let Some(id) = message.get("removeTarget").and_then(number) {
                        targets.remove(&id);
                        output
                            .send(json!({"targetChange": {"targetChangeType": "REMOVE", "targetIds": [id]}}))
                            .await?;
                    }
                    if let Some(add) = message.get("addTarget") {
                        let target = self.target(db, add)?;
                        // Fails here, not on a later tick, if the query is invalid.
                        self.selected(sb, db, &target.selector)?;
                        let id = match add.get("targetId").and_then(number).filter(|i| *i != 0) {
                            Some(id) => id,
                            None => {
                                while targets.contains_key(&next_id) {
                                    next_id += 1;
                                }
                                next_id
                            }
                        };
                        if targets.contains_key(&id) {
                            return Err(invalid(format!("Target {id} is already listening.")));
                        }
                        if targets.len() >= MAX_TARGETS {
                            return Err(CloudError::throttled("Too many targets on one stream."));
                        }
                        output
                            .send(json!({"targetChange": {"targetChangeType": "ADD", "targetIds": [id]}}))
                            .await?;
                        // No history is kept, so a resumed target starts over.
                        if add.get("resumeToken").is_some() || add.get("readTime").is_some() {
                            output
                                .send(json!({"targetChange": {"targetChangeType": "RESET", "targetIds": [id]}}))
                                .await?;
                        }
                        targets.insert(id, target);
                        self.publish_changes(sb, db, &mut targets, output).await?;
                    }
                }
                _ = poll.tick() => {
                    if let Some(db) = &db {
                        self.publish_changes(sb, db, &mut targets, output).await?;
                    }
                }
            }
        }
    }

    pub(crate) async fn write_stream(
        &self,
        ctx: &RequestContext,
        input: &mut dyn MessageSource,
        output: &mut dyn MessageSink,
    ) -> Result<(), CloudError> {
        let mut db: Option<Db> = None;
        let mut sequence = 0u64;
        while let Some(message) = input.recv().await {
            let message = message?;
            let writes = message["writes"].as_array().cloned().unwrap_or_default();
            let mut response = json!({});
            let db = match &db {
                Some(db) => db,
                None => {
                    response["streamId"] = json!(self.new_transaction());
                    db.insert(Db::of(message["database"].as_str().unwrap_or_default())?)
                }
            };
            if !writes.is_empty() {
                let plans = writes
                    .iter()
                    .map(|w| plan_of(db, w))
                    .collect::<Result<Vec<_>, _>>()?;
                let (at, results) = self.apply(&ctx.sandbox, db, plans, true)?;
                let results: Vec<Value> = results.into_iter().filter_map(Result::ok).collect();
                response["writeResults"] = json!(results);
                response["commitTime"] = json!(at);
            }
            sequence += 1;
            response["streamToken"] = json!(B64.encode(sequence.to_string()));
            output.send(response).await?;
        }
        Ok(())
    }
}
