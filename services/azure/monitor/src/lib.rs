#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod alerts;
mod evaluate;
mod notify;
mod validate;

use mcle_cloud_azure::shaper::{arm_id, delete_descendants, merge, overlay};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_telemetry::Telemetry;
use mcle_sdk::{
    CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

const METRIC_ALERT: &str = "metric_alert";

pub struct Monitor {
    generic: GenericCrudFacade,
    host: Host,
    telemetry: Telemetry,
    sender: notify::Sender,
    /// Sandboxes with a running evaluation loop.
    running: Mutex<HashSet<String>>,
    /// Raised when state is replaced; loops started before then stop.
    generation: AtomicU64,
    /// One change at a time: a handler reads records, changes them and writes them back.
    turn: Mutex<()>,
}

struct Facade(Arc<Monitor>);

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Facade(Arc::new(Monitor {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
        telemetry: Telemetry::new(host),
        sender: notify::Sender::new(host),
        running: Mutex::default(),
        generation: AtomicU64::new(0),
        turn: Mutex::new(()),
    })))
}

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Monitor {
    fn crud(
        self: &Arc<Self>,
        ctx: &RequestContext,
        meta: &'static OpMeta,
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let _turn = held(&self.turn);
        let binding = meta
            .crud
            .ok_or_else(|| CloudError::not_implemented("monitor", meta.name))?;
        let id = arm_id(&input.path);
        let key = id.to_ascii_lowercase();
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        if matches!(binding.verb, CrudVerb::Upsert | CrudVerb::Update) {
            // Judge the body the write would leave behind.
            let res = gen::CRUD_RESOURCES
                .iter()
                .find(|r| r.type_name == binding.resource)
                .ok_or_else(|| CloudError::internal("undeclared CRUD resource"))?;
            let mut body = match binding.verb {
                CrudVerb::Update => engine
                    .get(sb, binding.resource, &key)
                    .map(|r| r.body)
                    .unwrap_or_default(),
                _ => res
                    .hint("defaults")
                    .and_then(|d| serde_json::from_str(d).ok())
                    .unwrap_or_else(|| serde_json::json!({})),
            };
            if binding.verb == CrudVerb::Update {
                if !body.is_null() {
                    merge(&mut body, &input.body);
                }
            } else {
                overlay(&mut body, &input.body);
            }
            if let Some(l) = body["location"].as_str() {
                body["location"] = Value::from(l.to_ascii_lowercase().replace(' ', ""));
            }
            if !body.is_null() {
                match binding.resource {
                    METRIC_ALERT => validate::metric_alert(engine, sb, &body)?,
                    "action_group" => validate::action_groups(&body)?,
                    "activity_log_alert" => validate::activity_log_alert(engine, sb, &body)?,
                    _ => validate::autoscale(engine, sb, &id, &body)?,
                }
            }
            if binding.verb == CrudVerb::Upsert && !input.body.is_object() {
                input.body = serde_json::json!({});
            }
        }
        let out = self.generic.serve_now(ctx, meta, input)?;
        if binding.resource == METRIC_ALERT {
            match binding.verb {
                CrudVerb::Delete => delete_descendants(engine, sb, &id),
                // A changed alert starts over.
                CrudVerb::Upsert | CrudVerb::Update => {
                    delete_descendants(engine, sb, &id);
                    self.watch(sb);
                }
                _ => {}
            }
        }
        Ok(out)
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Facade {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    fn restored(&self, sandboxes: &[SandboxId]) {
        self.0.sender.pusher.restored(sandboxes);
        {
            let mut running = held(&self.0.running);
            self.0.generation.fetch_add(1, Ordering::SeqCst);
            running.clear();
        }
        for sb in sandboxes {
            self.0.watch(sb);
        }
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        use gen::op::*;
        let me = &self.0;
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        match op {
            METRIC_ALERTS_STATUS_LIST | METRIC_ALERTS_STATUS_LIST_BY_NAME => me.status(ctx, &input),
            ACTION_GROUPS_CREATE_NOTIFICATIONS_AT_ACTION_GROUP_RESOURCE_LEVEL => {
                me.test_notifications(ctx, &input).await
            }
            ACTION_GROUPS_GET_TEST_NOTIFICATIONS_AT_ACTION_GROUP_RESOURCE_LEVEL => {
                me.notification_status(ctx, &input)
            }
            _ => me.crud(ctx, meta, input),
        }
    }
}
