#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod container_instances;
mod extras;
mod spec;
mod task_sets;
mod tasks;

use mcle_engine_crud::{CrudEngine, GenericCrudFacade, NoShaper};
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, SandboxId, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const TASK_DEFINITION: &str = "task_definition";

/// Generic CRUD for clusters; task definitions are versioned per family and `DescribeClusters`
/// reports names that match nothing as failures.
pub struct Ecs {
    generic: GenericCrudFacade,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Facade(Arc::new(Ecs {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
    })))
}

/// Resumed tasks run in the background, so the facade shares its state.
struct Facade(Arc<Ecs>);

fn scope(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn client_error(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg.into()).with_code("ClientException")
}

/// `family`, `family:revision` or a task-definition ARN, as (family, revision).
fn parse_reference(reference: &str) -> (String, Option<u64>) {
    let tail = reference
        .rsplit_once("task-definition/")
        .map_or(reference, |(_, t)| t);
    match tail.rsplit_once(':') {
        Some((family, rev)) => match rev.parse() {
            Ok(r) => (family.to_string(), Some(r)),
            Err(_) => (tail.to_string(), None),
        },
        None => (tail.to_string(), None),
    }
}

fn revision_of(rec: &CrudRecord) -> u64 {
    rec.body["revision"].as_u64().unwrap_or(0)
}

fn family_of(rec: &CrudRecord) -> &str {
    rec.body["family"].as_str().unwrap_or_default()
}

fn view(rec: &CrudRecord) -> Value {
    let mut body = rec.body.clone();
    let tags = body
        .as_object_mut()
        .and_then(|o| o.remove("_tags"))
        .unwrap_or_else(|| json!([]));
    json!({"taskDefinition": body, "tags": tags})
}

impl Ecs {
    fn epoch(&self) -> Value {
        json!(self.host.clock.now().unix_timestamp_nanos() as f64 / 1e9)
    }

    fn definitions(&self, ctx: &RequestContext) -> Vec<CrudRecord> {
        let (account, region) = scope(ctx);
        let mut all = CrudEngine::new(&self.host).list(
            &ctx.sandbox,
            TASK_DEFINITION,
            &format!("{account}/{region}"),
        );
        all.sort_by(|a, b| (family_of(a), revision_of(a)).cmp(&(family_of(b), revision_of(b))));
        all
    }

    fn resolve(&self, ctx: &RequestContext, reference: &str) -> Result<CrudRecord, CloudError> {
        if let Some(rest) = reference.strip_prefix("arn:") {
            let mut parts = rest.splitn(5, ':');
            let (region, account) = (
                parts.nth(2).unwrap_or_default(),
                parts.next().unwrap_or_default(),
            );
            if (account.to_string(), region.to_string()) != scope(ctx) {
                return Err(client_error("Unable to describe task definition."));
            }
        }
        let (family, revision) = parse_reference(reference);
        let found = self.definitions(ctx).into_iter().rfind(|r| {
            family_of(r) == family
                && match revision {
                    Some(n) => revision_of(r) == n,
                    None => r.body["status"] == "ACTIVE",
                }
        });
        found.ok_or_else(|| client_error("Unable to describe task definition."))
    }

    fn register(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let mut body: Map<String, Value> = input.body.as_object().cloned().unwrap_or_default();
        let family = body
            .get("family")
            .and_then(Value::as_str)
            .filter(|f| !f.is_empty())
            .ok_or_else(|| client_error("Family can not be blank."))?
            .to_string();
        let tags = body.remove("tags").unwrap_or_else(|| json!([]));
        let revision = self
            .definitions(ctx)
            .iter()
            .filter(|r| family_of(r) == family)
            .map(revision_of)
            .max()
            .unwrap_or(0)
            + 1;
        let (account, region) = scope(ctx);
        let name = format!("{family}:{revision}");
        for (k, v) in [
            ("requiresAttributes", json!([])),
            ("placementConstraints", json!([])),
            ("compatibilities", json!(["EC2", "FARGATE"])),
            ("volumes", json!([])),
        ] {
            body.entry(k).or_insert(v);
        }
        body.insert(
            "taskDefinitionArn".into(),
            json!(format!(
                "arn:aws:ecs:{region}:{account}:task-definition/{name}"
            )),
        );
        body.insert("revision".into(), json!(revision));
        body.insert("status".into(), json!("ACTIVE"));
        body.insert("registeredAt".into(), self.epoch());
        body.insert("_tags".into(), tags);
        let target = CrudTarget {
            id: format!("{account}/{region}/{name}"),
            name,
            parent: format!("{account}/{region}"),
        };
        let rec = CrudEngine::new(&self.host)
            .create(&ctx.sandbox, TASK_DEFINITION, &target, Value::Object(body))?
            .ok_or_else(|| client_error("Task definition already registered."))?;
        Ok(OpOutput::json(view(&rec)))
    }

    fn deregister(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let reference = input.body["taskDefinition"].as_str().unwrap_or_default();
        let rec = self.resolve(ctx, reference)?;
        let mut body = rec.body.clone();
        body["status"] = json!("INACTIVE");
        body["deregisteredAt"] = self.epoch();
        let rec = CrudEngine::new(&self.host).replace(&ctx.sandbox, rec, body)?;
        Ok(OpOutput::json(
            json!({"taskDefinition": view(&rec)["taskDefinition"]}),
        ))
    }

    fn list(&self, ctx: &RequestContext, input: &OpInput) -> OpOutput {
        let status = input.body["status"].as_str().unwrap_or("ACTIVE");
        let prefix = input.body["familyPrefix"].as_str().unwrap_or_default();
        let mut recs: Vec<CrudRecord> = self
            .definitions(ctx)
            .into_iter()
            .filter(|r| r.body["status"] == status && family_of(r).starts_with(prefix))
            .collect();
        if input.body["sort"] == "DESC" {
            recs.reverse();
        }
        let arns: Vec<Value> = recs
            .iter()
            .map(|r| r.body["taskDefinitionArn"].clone())
            .collect();
        OpOutput::json(json!({"taskDefinitionArns": arns}))
    }

    /// Deleting returns the cluster as it was, marked `INACTIVE`.
    fn delete_cluster(
        &self,
        ctx: &RequestContext,
        meta: &OpMeta,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let describe = gen::OPS
            .iter()
            .find(|m| m.name == "DescribeClusters")
            .ok_or_else(|| CloudError::internal("DescribeClusters missing"))?;
        let name = input.body["cluster"].as_str().unwrap_or_default();
        let name = name.rsplit('/').next().unwrap_or(name).to_string();
        let mut probe = input.clone();
        probe.body = json!({});
        let all = self.generic.serve_now(ctx, describe, probe)?;
        let before = match all.body {
            Body::Json(v) => v["clusters"].as_array().and_then(|a| {
                a.iter()
                    .find(|c| c["clusterName"] == name.as_str())
                    .cloned()
            }),
            _ => None,
        };
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        if let Some(mut cluster) = before {
            cluster["status"] = json!("INACTIVE");
            out.body = Body::Json(json!({"cluster": cluster}));
        }
        Ok(out)
    }

    fn describe_clusters(
        &self,
        ctx: &RequestContext,
        meta: &OpMeta,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let wanted: Vec<String> = input.body["clusters"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        if wanted.is_empty() {
            return Ok(out);
        }
        if let Body::Json(v) = &mut out.body {
            let all = v["clusters"].as_array().cloned().unwrap_or_default();
            let name = |w: &str| w.rsplit('/').next().unwrap_or(w).to_string();
            let kept: Vec<Value> = all
                .into_iter()
                .filter(|c| wanted.iter().any(|w| c["clusterName"] == name(w).as_str()))
                .collect();
            let failures: Vec<Value> = wanted
                .iter()
                .filter(|w| !kept.iter().any(|c| c["clusterName"] == name(w).as_str()))
                .map(|w| json!({"arn": w, "reason": "MISSING"}))
                .collect();
            v["clusters"] = Value::Array(kept);
            v["failures"] = Value::Array(failures);
        }
        Ok(out)
    }
}

impl Ecs {
    /// The operations that only read and write records, one at a time.
    fn stored(
        &self,
        ctx: &RequestContext,
        meta: &'static OpMeta,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let _turn = turn();
        match meta.name {
            "DescribeClusters" => {
                let mut out = self.describe_clusters(ctx, meta, input)?;
                self.count_instances(ctx, &mut out);
                Ok(out)
            }
            "ListTagsForResource" | "TagResource" | "UntagResource" => self.tags(ctx, meta, input),
            "ListClusters" => self.list_clusters(ctx, &input),
            "UpdateCluster" | "UpdateClusterSettings" | "PutClusterCapacityProviders" => {
                self.update_cluster(ctx, meta, input)
            }
            "CreateCapacityProvider" => self.create_provider(ctx, &input),
            "DescribeCapacityProviders" => self.describe_providers(ctx, &input),
            "UpdateCapacityProvider" => self.update_provider(ctx, &input),
            "DeleteCapacityProvider" => self.delete_provider(ctx, &input),
            "PutAccountSetting"
            | "PutAccountSettingDefault"
            | "DeleteAccountSetting"
            | "ListAccountSettings" => self.account_settings(ctx, meta.name, &input),
            "ListTaskDefinitionFamilies" => self.list_families(ctx, &input),
            "DeleteTaskDefinitions" => self.delete_definitions(ctx, &input),
            "DeleteCluster" => {
                let cluster = input.body["cluster"].as_str().unwrap_or_default();
                self.check_cluster_empty(ctx, cluster)?;
                self.delete_cluster(ctx, meta, input)
            }
            "RegisterTaskDefinition" => self.register(ctx, &input),
            "DescribeTaskDefinition" => {
                let reference = input.body["taskDefinition"].as_str().unwrap_or_default();
                Ok(OpOutput::json(view(&self.resolve(ctx, reference)?)))
            }
            "DeregisterTaskDefinition" => self.deregister(ctx, &input),
            "ListTaskDefinitions" => Ok(self.list(ctx, &input)),
            "StopTask" => self.stop_task(ctx, &input),
            "DescribeTasks" => self.describe_tasks(ctx, &input),
            "ListTasks" => self.list_tasks(ctx, &input),
            "DescribeServices" => self.describe_services(ctx, &input),
            "ListServices" => self.list_services(ctx, &input),
            "RegisterContainerInstance"
            | "DeregisterContainerInstance"
            | "DescribeContainerInstances"
            | "ListContainerInstances"
            | "UpdateContainerInstancesState"
            | "PutAttributes"
            | "DeleteAttributes"
            | "ListAttributes" => self.instance_op(ctx, meta.name, &input),
            // The gateway has judged `iam:PassRole` by now.
            "McleCheckPassRole" => Ok(OpOutput::json(json!({}))),
            _ => self.generic.serve_now(ctx, meta, input),
        }
    }
}

pub(crate) fn turn() -> std::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TURN.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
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
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(self.0.clone().resume(sandboxes.to_vec()));
        }
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let ecs = &self.0;
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        match meta.name {
            "RunTask" => ecs.run_task(ctx, &input).await,
            "CreateService" => ecs.create_service(ctx, &input).await,
            "UpdateService" => ecs.update_service(ctx, &input).await,
            "DeleteService" => ecs.delete_service(ctx, &input).await,
            "StartTask" => ecs.start_task(ctx, &input).await,
            "CreateTaskSet"
            | "UpdateTaskSet"
            | "UpdateServicePrimaryTaskSet"
            | "DeleteTaskSet"
            | "DescribeTaskSets" => ecs.task_set_op(ctx, meta.name, &input).await,
            _ => ecs.stored(ctx, meta, input),
        }
    }
}
