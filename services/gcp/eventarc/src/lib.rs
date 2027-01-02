#![forbid(unsafe_code)]

//! Eventarc triggers. Pub/Sub and Cloud Storage publish events on the bus; each matching
//! trigger posts a binary-mode CloudEvent to its function as the trigger's service account.

#[path = "../gen/mod.rs"]
pub mod gen;

mod deliver;

use async_trait::async_trait;
use mcle_cloud_gcp::iam;
use mcle_cloud_gcp::{ts, EVENTARC_KIND};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{
    CallTarget, CloudAdapter, CloudError, CloudId, Host, InternalCall, OpId, OpInput, OpMeta,
    OpOutput, RequestContext, ResourceId, RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::{Arc, Weak};

pub(crate) const PUBSUB_PUBLISHED: &str = "google.cloud.pubsub.topic.v1.messagePublished";
const STORAGE_EVENTS: [&str; 4] = [
    "google.cloud.storage.object.v1.finalized",
    "google.cloud.storage.object.v1.deleted",
    "google.cloud.storage.object.v1.archived",
    "google.cloud.storage.object.v1.metadataUpdated",
];
/// The members a caller sets; the rest are the service's.
const SETTABLE: [&str; 9] = [
    "name",
    "eventFilters",
    "serviceAccount",
    "destination",
    "transport",
    "labels",
    "eventDataContentType",
    "retryPolicy",
    "etag",
];

pub struct Eventarc {
    pub(crate) generic: GenericCrudFacade,
    pub(crate) host: Host,
    pub(crate) sender: deliver::Sender,
}

struct Facade(Arc<Eventarc>);

const CHANNEL_CONFIG: &str = "eventarc_channel_config";

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    let eventarc = Arc::new(Eventarc {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
        sender: deliver::Sender::default(),
    });
    let me: Weak<Eventarc> = Arc::downgrade(&eventarc);
    mcle_engine_pubsub::relay::on(host, "eventarc", EVENTARC_KIND, move |ctx, input| {
        if let Some(e) = me.upgrade() {
            e.route(ctx, &input["event"]);
        }
        Ok(())
    });
    Arc::new(Facade(eventarc))
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("INVALID_ARGUMENT")
}

/// The value of the filter on `attribute`.
pub(crate) fn filter<'a>(trigger: &'a Value, attribute: &str) -> Option<&'a str> {
    trigger["eventFilters"]
        .as_array()?
        .iter()
        .find(|f| f["attribute"] == attribute)?["value"]
        .as_str()
}

fn check_filters(body: &Value) -> Result<&str, CloudError> {
    let filters = body["eventFilters"]
        .as_array()
        .filter(|f| !f.is_empty() && f.len() <= 10)
        .ok_or_else(|| invalid("eventFilters is required"))?;
    for f in filters {
        if f["operator"].as_str().is_some_and(|o| !o.is_empty()) {
            return Err(invalid("MCLE supports exact-match event filters only"));
        }
    }
    let kind = filter(body, "type").ok_or_else(|| invalid("a filter on type is required"))?;
    let allowed: &[&str] = match kind {
        PUBSUB_PUBLISHED => &["type"],
        k if STORAGE_EVENTS.contains(&k) => &["type", "bucket"],
        other => {
            return Err(invalid(format!(
                "MCLE does not deliver {other} events through Eventarc"
            )))
        }
    };
    let extra = filters
        .iter()
        .find(|f| !allowed.iter().any(|a| f["attribute"] == *a));
    if let Some(f) = extra {
        return Err(invalid(format!(
            "attribute {} cannot filter {kind}",
            f["attribute"]
        )));
    }
    if kind != PUBSUB_PUBLISHED && filter(body, "bucket").is_none() {
        return Err(invalid(format!("{kind} needs a filter on bucket")));
    }
    Ok(kind)
}

impl Eventarc {
    /// The function a destination names, which must exist.
    pub(crate) fn function(
        &self,
        ctx: &RequestContext,
        project: &str,
        destination: &Value,
    ) -> Option<(String, Value)> {
        let name = match destination["cloudRun"]["service"].as_str() {
            Some(service) => {
                let region = destination["cloudRun"]["region"].as_str()?;
                format!("projects/{project}/locations/{region}/functions/{service}")
            }
            None => destination["cloudFunction"].as_str()?.to_string(),
        };
        let record = self.generic.engine().get(&ctx.sandbox, "function", &name)?;
        Some((name, record.body))
    }

    async fn call(
        &self,
        ctx: &RequestContext,
        service: &str,
        op: &str,
        path: Vec<(&str, String)>,
        body: Value,
    ) -> Result<OpOutput, CloudError> {
        self.host
            .invoker()?
            .call(InternalCall {
                cloud: CloudId::GCP,
                target: CallTarget::Op {
                    service: service.into(),
                    op: op.into(),
                    path_params: path.into_iter().map(|(k, v)| (k.into(), v)).collect(),
                },
                sandbox: ctx.sandbox.clone(),
                principal: ctx.principal.clone(),
                scope: ctx.scope.clone(),
                query: Vec::new(),
                headers: Vec::new(),
                body,
                raw: Default::default(),
                origin: ResourceId::GcpName {
                    service: Some("eventarc".into()),
                    path: "triggers".into(),
                },
                depth: 1,
            })
            .await
    }

    /// Refuses a caller who may not act as the trigger's service account.
    async fn act_as(&self, ctx: &RequestContext, account: &str) -> Result<(), CloudError> {
        self.call(
            ctx,
            "iam",
            "projects.serviceAccounts.actAs",
            vec![
                ("projectsId", "-".into()),
                ("serviceAccountsId", account.into()),
            ],
            Value::Null,
        )
        .await
        .map(drop)
    }

    /// Checks a whole trigger as it will be stored.
    fn check(&self, ctx: &RequestContext, project: &str, body: &Value) -> Result<(), CloudError> {
        check_filters(body)?;
        // actAs finds an account by its unique id too, but the trigger runs as this string.
        if !body["serviceAccount"]
            .as_str()
            .is_some_and(|a| a.contains('@') && !a.contains('/'))
        {
            return Err(invalid(
                "trigger.service_account must be a service account's email",
            ));
        }
        let destination = &body["destination"];
        for unsupported in ["gke", "httpEndpoint", "workflow", "networkConfig"] {
            if !destination[unsupported].is_null() {
                return Err(invalid(format!(
                    "MCLE does not deliver to a {unsupported} destination"
                )));
            }
        }
        if self.function(ctx, project, destination).is_none() {
            return Err(invalid(
                "destination must be a Cloud Function, or the Cloud Run service of one: \
                 MCLE runs no Cloud Run containers",
            ));
        }
        if body["eventDataContentType"]
            .as_str()
            .is_some_and(|t| !t.is_empty() && t != "application/json")
        {
            return Err(invalid("MCLE delivers application/json event data"));
        }
        Ok(())
    }

    fn policy(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let name = iam::resource_name(input);
        // The collection `messageBuses` holds `message_bus` records.
        let collection = name.rsplit('/').nth(1).unwrap_or_default();
        let ty = match collection {
            "triggers" => "trigger",
            "channels" => "channel",
            "channelConnections" => "channel_connection",
            "messageBuses" => "message_bus",
            "pipelines" => "pipeline",
            "enrollments" => "enrollment",
            _ => "google_api_source",
        };
        if self.generic.engine().get(&ctx.sandbox, ty, &name).is_none() {
            return Err(
                CloudError::not_found(format!("Resource '{name}' was not found"))
                    .with_code("NOT_FOUND"),
            );
        }
        iam::serve_policy_op(&self.host, ctx, op, &name, input)
            .unwrap_or_else(|| Err(CloudError::not_implemented("eventarc", op)))
    }

    /// One per location; it only holds the key that encrypts Google events.
    fn channel_config(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let engine = self.generic.engine();
        let parent = format!(
            "projects/{}/locations/{}",
            input.param("projectsId").unwrap_or_default(),
            input.param("locationsId").unwrap_or_default()
        );
        let name = format!("{parent}/googleChannelConfig");
        let _config = engine.lock(&ctx.sandbox, CHANNEL_CONFIG, &name);
        let held = engine.get(&ctx.sandbox, CHANNEL_CONFIG, &name);
        if !op.ends_with("updateGoogleChannelConfig") {
            let body = held.map_or_else(|| json!({"name": name}), |r| r.body);
            return Ok(OpOutput::json(body));
        }
        let mut body = json!({"name": name, "updateTime": ts(self.host.clock.now())});
        if let Some(key) = input.body["cryptoKeyName"]
            .as_str()
            .filter(|k| !k.is_empty())
        {
            body["cryptoKeyName"] = json!(key);
        }
        if let Some(record) = held {
            engine.replace(&ctx.sandbox, record, body.clone())?;
        } else {
            let target = CrudTarget {
                id: name.clone(),
                name: name.clone(),
                parent: format!("{parent}/"),
            };
            engine.create(&ctx.sandbox, CHANNEL_CONFIG, &target, body.clone())?;
        }
        Ok(OpOutput::json(body))
    }

    async fn create(&self, ctx: &RequestContext, input: &mut OpInput) -> Result<(), CloudError> {
        let project = input.param("projectsId").unwrap_or_default().to_string();
        let location = input.param("locationsId").unwrap_or_default().to_string();
        let id = mcle_cloud_gcp::query(input, "triggerId")
            .unwrap_or_default()
            .to_string();
        let valid = id.len() <= 63
            && id.starts_with(|c: char| c.is_ascii_lowercase())
            && id
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-');
        if !valid {
            return Err(invalid(format!("Invalid trigger ID: {id:?}")));
        }
        if let Some(extra) = input
            .body
            .as_object()
            .and_then(|o| o.keys().find(|k| !SETTABLE.contains(&k.as_str())).cloned())
        {
            return Err(invalid(format!("MCLE does not support trigger.{extra}")));
        }
        self.check(ctx, &project, &input.body)?;
        let account = input.body["serviceAccount"].as_str().unwrap_or_default();
        self.act_as(ctx, account).await?;

        let now = ts(self.host.clock.now());
        let uid = self.host.ids.uuid().to_string();
        if filter(&input.body, "type") == Some(PUBSUB_PUBLISHED) {
            // A topic the caller names is used as it is; otherwise one is made for the trigger.
            let named = input.body["transport"]["pubsub"]["topic"]
                .as_str()
                .filter(|t| !t.is_empty())
                .map(str::to_string);
            let topic = match named {
                Some(t) => t,
                None => {
                    let short = format!("eventarc-{location}-{id}-{}", self.host.ids.hex(3));
                    let name = format!("projects/{project}/topics/{short}");
                    self.call(
                        ctx,
                        "pubsub",
                        "projects.topics.create",
                        vec![("projectsId", project.clone()), ("topicsId", short)],
                        json!({}),
                    )
                    .await?;
                    name
                }
            };
            input.body["transport"] = json!({"pubsub": {
                "topic": topic,
                "subscription": format!("projects/{project}/subscriptions/eventarc-{location}-{id}-sub"),
            }});
        }
        input.body["uid"] = json!(uid);
        input.body["updateTime"] = json!(now);
        input.body["etag"] = json!(uid);
        Ok(())
    }

    async fn patch(&self, ctx: &RequestContext, input: &mut OpInput) -> Result<(), CloudError> {
        let project = input.param("projectsId").unwrap_or_default().to_string();
        let name = format!(
            "projects/{project}/locations/{}/triggers/{}",
            input.param("locationsId").unwrap_or_default(),
            input.param("triggersId").unwrap_or_default()
        );
        let Some(existing) = self.generic.engine().get(&ctx.sandbox, "trigger", &name) else {
            return Ok(());
        };
        let mask = mcle_cloud_gcp::query(input, "updateMask").unwrap_or("*");
        let changed: Vec<&str> = SETTABLE
            .into_iter()
            .filter(|m| *m != "name" && *m != "etag")
            .filter(|m| match mask {
                "*" => !input.body[*m].is_null(),
                mask => mask.split(',').any(|f| f.split('.').next() == Some(*m)),
            })
            .collect();
        if changed.contains(&"transport") {
            return Err(invalid("a trigger's transport cannot be changed"));
        }
        let mut next = existing.body.clone();
        for member in &changed {
            next[*member] = input.body[*member].clone();
        }
        self.check(ctx, &project, &next)?;
        let account = next["serviceAccount"].as_str().unwrap_or_default();
        self.act_as(ctx, account).await?;
        input.body["updateTime"] = json!(ts(self.host.clock.now()));
        if let Some((_, mask)) = input.query.iter_mut().find(|(k, _)| k == "updateMask") {
            mask.push_str(",updateTime");
        }
        Ok(())
    }
}

#[async_trait]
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
    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        mcle_cloud_gcp::refuse_dry_run(&input)?;
        if meta.name.ends_with("IamPolicy") || meta.name.ends_with(".testIamPermissions") {
            return self.0.policy(ctx, meta.name, &input);
        }
        if meta.name.ends_with("GoogleChannelConfig") {
            return self.0.channel_config(ctx, meta.name, &input);
        }
        match meta.name {
            "projects.locations.triggers.create" => self.0.create(ctx, &mut input).await?,
            "projects.locations.triggers.patch" => self.0.patch(ctx, &mut input).await?,
            _ => {}
        }
        if matches!(ctx.scope, Scope::Gcp { .. }) && meta.name.ends_with(".triggers.delete") {
            let name = format!(
                "projects/{}/locations/{}/triggers/{}",
                input.param("projectsId").unwrap_or_default(),
                input.param("locationsId").unwrap_or_default(),
                input.param("triggersId").unwrap_or_default()
            );
            let existing = self.0.generic.engine().get(&ctx.sandbox, "trigger", &name);
            let out = self.0.generic.serve(ctx, meta, input).await?;
            // The topic made for the trigger goes with it; one the caller named stays.
            let made = existing.and_then(|t| {
                let topic = t.body["transport"]["pubsub"]["topic"].as_str()?;
                let (project, id) = topic.strip_prefix("projects/")?.split_once("/topics/")?;
                let prefix = format!(
                    "eventarc-{}-{}-",
                    name.split('/').nth(3)?,
                    name.rsplit('/').next()?
                );
                id.starts_with(&prefix)
                    .then(|| (project.to_string(), id.to_string()))
            });
            if let Some((project, id)) = made {
                // A topic already deleted by hand is not an error.
                let _ = self
                    .0
                    .call(
                        ctx,
                        "pubsub",
                        "projects.topics.delete",
                        vec![("projectsId", project), ("topicsId", id)],
                        Value::Null,
                    )
                    .await;
            }
            return Ok(out);
        }
        self.0.generic.serve(ctx, meta, input).await
    }
}
