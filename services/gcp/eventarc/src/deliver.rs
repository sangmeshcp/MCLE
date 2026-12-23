//! Matching events to triggers and posting them.

use crate::{filter, Eventarc, PUBSUB_PUBLISHED};
use bytes::Bytes;
use mcle_sdk::{
    CallTarget, CloudId, InternalCall, Principal, RequestContext, ResourceId, SandboxId, Scope,
};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

/// Deliveries on the wire at once.
const IN_FLIGHT: usize = 16;
/// Deliveries waiting or on the wire; more are dropped, so a trigger that feeds itself stays
/// bounded.
const MAX_PENDING: usize = 10_000;
const ATTEMPTS: u32 = 5;

pub(crate) struct Sender {
    slots: Arc<Semaphore>,
    pending: Arc<AtomicUsize>,
}

impl Default for Sender {
    fn default() -> Self {
        Sender {
            slots: Arc::new(Semaphore::new(IN_FLIGHT)),
            pending: Arc::default(),
        }
    }
}

/// Whether `trigger`, in `project`, takes `event`.
fn takes(trigger: &Value, project: &str, event: &Value) -> bool {
    if filter(trigger, "type") != event["type"].as_str() {
        return false;
    }
    if event["type"] == PUBSUB_PUBLISHED {
        return trigger["transport"]["pubsub"]["topic"]
            .as_str()
            .is_some_and(|t| {
                t.starts_with(&format!("projects/{project}/"))
                    && event["source"].as_str() == Some(&format!("//pubsub.googleapis.com/{t}"))
            });
    }
    let bucket = filter(trigger, "bucket").unwrap_or_default();
    event["source"].as_str()
        == Some(&format!(
            "//storage.googleapis.com/projects/_/buckets/{bucket}"
        ))
}

struct Delivery {
    sandbox: SandboxId,
    trigger: String,
    uid: Value,
    call: InternalCall,
}

fn clone_call(c: &InternalCall) -> InternalCall {
    InternalCall {
        cloud: c.cloud.clone(),
        target: match &c.target {
            CallTarget::Op {
                service,
                op,
                path_params,
            } => CallTarget::Op {
                service: service.clone(),
                op: op.clone(),
                path_params: path_params.clone(),
            },
            CallTarget::Rest { method, path } => CallTarget::Rest {
                method: method.clone(),
                path: path.clone(),
            },
        },
        sandbox: c.sandbox.clone(),
        principal: c.principal.clone(),
        scope: c.scope.clone(),
        query: c.query.clone(),
        headers: c.headers.clone(),
        body: c.body.clone(),
        raw: c.raw.clone(),
        origin: c.origin.clone(),
        depth: c.depth,
    }
}

impl Eventarc {
    /// Sends an event to every trigger that takes it.
    pub(crate) fn route(self: &Arc<Self>, ctx: &RequestContext, event: &Value) {
        for record in self
            .generic
            .engine()
            .list(&ctx.sandbox, "trigger", "projects/")
        {
            let project = record.id.split('/').nth(1).unwrap_or_default().to_string();
            if takes(&record.body, &project, event) {
                self.send(ctx, &record.id, &project, &record.body, event);
            }
        }
    }

    fn send(
        self: &Arc<Self>,
        ctx: &RequestContext,
        name: &str,
        project: &str,
        trigger: &Value,
        event: &Value,
    ) {
        let destination = &trigger["destination"];
        let Some((function, body)) = self.function(ctx, project, destination) else {
            return;
        };
        let uri = body["serviceConfig"]["uri"].as_str().unwrap_or_default();
        let host = uri.trim_start_matches("https://").to_string();
        let email = trigger["serviceAccount"]
            .as_str()
            .unwrap_or_default()
            .rsplit('/')
            .next()
            .unwrap_or_default();
        let region = function.split('/').nth(3).unwrap_or_default().to_string();
        let path = destination["cloudRun"]["path"]
            .as_str()
            .unwrap_or_default()
            .trim_start_matches('/')
            .to_string();
        let mut headers = vec![
            ("host".to_string(), host),
            ("content-type".to_string(), "application/json".to_string()),
            ("ce-specversion".to_string(), "1.0".to_string()),
        ];
        for attribute in ["id", "source", "type", "time", "subject"] {
            if let Some(v) = event[attribute].as_str() {
                // Header values cannot hold line breaks or other control characters.
                let v: String = v.chars().filter(|c| !c.is_control()).collect();
                headers.push((format!("ce-{attribute}"), v));
            }
        }
        let data = match event["type"] == PUBSUB_PUBLISHED {
            true => {
                let mut data = event["data"].clone();
                data["subscription"] = trigger["transport"]["pubsub"]["subscription"].clone();
                data
            }
            false => event["data"].clone(),
        };
        let call = InternalCall {
            cloud: CloudId::GCP,
            target: CallTarget::Op {
                service: "cloudfunctions".into(),
                op: match path.is_empty() {
                    true => "invoke.postRoot".into(),
                    false => "invoke.post".into(),
                },
                path_params: match path.is_empty() {
                    true => Vec::new(),
                    false => vec![("path".into(), path)],
                },
            },
            sandbox: ctx.sandbox.clone(),
            principal: Principal {
                cloud: Some(CloudId::GCP),
                kind: "serviceAccount".into(),
                id: format!("serviceAccount:{email}"),
                access_key: None,
                account: Some(project.to_string()),
                region: Some(region.clone()),
                claims: json!({ "email": email }),
            },
            scope: Scope::Gcp {
                project: project.to_string(),
                location: region,
            },
            query: Vec::new(),
            headers,
            body: data.clone(),
            raw: Bytes::from(data.to_string()),
            origin: ResourceId::GcpName {
                service: Some("eventarc".into()),
                path: name.to_string(),
            },
            depth: 1,
        };
        self.spawn(Delivery {
            sandbox: ctx.sandbox.clone(),
            trigger: name.to_string(),
            uid: trigger["uid"].clone(),
            call,
        });
    }

    fn spawn(self: &Arc<Self>, delivery: Delivery) {
        let pending = self.sender.pending.clone();
        if pending.fetch_add(1, Ordering::SeqCst) >= MAX_PENDING {
            pending.fetch_sub(1, Ordering::SeqCst);
            return;
        }
        let slots = self.sender.slots.clone();
        let me = Arc::downgrade(self);
        tokio::spawn(async move {
            for attempt in 0..ATTEMPTS {
                if attempt > 0 {
                    tokio::time::sleep(Duration::from_millis(200 << attempt)).await;
                }
                let Ok(_slot) = slots.acquire().await else {
                    break;
                };
                let Some(eventarc) = me.upgrade() else {
                    break;
                };
                // A trigger deleted or replaced meanwhile, or a reset, ends the retries.
                let current = eventarc
                    .generic
                    .engine()
                    .get(&delivery.sandbox, "trigger", &delivery.trigger)
                    .is_some_and(|t| t.body["uid"] == delivery.uid);
                if !current {
                    break;
                }
                let Ok(invoker) = eventarc.host.invoker() else {
                    break;
                };
                match invoker.call(clone_call(&delivery.call)).await {
                    Ok(out) if (200..300).contains(&out.status) => break,
                    _ => {}
                }
            }
            pending.fetch_sub(1, Ordering::SeqCst);
        });
    }
}
