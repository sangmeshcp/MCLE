#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mcle_cloud_gcp::outbound::{self, Outbound};
use mcle_cloud_gcp::{iam, tokens, ts};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_pubsub::relay;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, ResourceId,
    RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

pub struct CloudScheduler {
    generic: GenericCrudFacade,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(CloudScheduler {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
    })
}

/// The `google.rpc.Code` of the HTTP status a target answered.
fn rpc_code(status: u16) -> u8 {
    match status {
        400 => 3,
        401 => 16,
        403 => 7,
        404 => 5,
        409 => 10,
        429 => 8,
        501 => 12,
        503 => 14,
        504 => 4,
        500..=599 => 13,
        _ => 2,
    }
}

impl CloudScheduler {
    /// One attempt at the job's target, recorded as its last attempt.
    async fn attempt(
        &self,
        ctx: &RequestContext,
        name: &str,
        job: &mut Value,
        depth: u8,
    ) -> Result<(), CloudError> {
        let now = ts(self.host.clock.now());
        let status = if job["pubsubTarget"].is_object() {
            let target = &job["pubsubTarget"];
            let topic = target["topicName"].as_str().unwrap_or_default();
            let scope = Scope::Gcp {
                project: topic.split('/').nth(1).unwrap_or_default().to_string(),
                location: "global".into(),
            };
            let message = json!({"data": target["data"], "attributes": target["attributes"]});
            relay::send(
                &self.host,
                ctx,
                &scope,
                "gcp:pubsub:Publish",
                topic,
                json!({"topic": topic, "message": message}),
            );
            json!({})
        } else if job["httpTarget"].is_object() {
            let code = match self.call(ctx, name, job, depth).await {
                Ok(out) => out.status,
                Err(e) => e.http_status,
            };
            match code {
                200..=299 => json!({}),
                _ => json!({"code": rpc_code(code), "message": format!("URL_ERROR: HTTP {code}")}),
            }
        } else {
            return Err(CloudError::not_implemented(
                "cloudscheduler",
                "App Engine targets",
            ));
        };
        job["lastAttemptTime"] = json!(now);
        job["status"] = status;
        Ok(())
    }

    async fn call(
        &self,
        ctx: &RequestContext,
        name: &str,
        job: &Value,
        depth: u8,
    ) -> Result<OpOutput, CloudError> {
        let target = &job["httpTarget"];
        let url = target["uri"].as_str().unwrap_or_default().to_string();
        let mut headers: Vec<(String, String)> = target["headers"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
            .collect();
        let job_id = name.rsplit('/').next().unwrap_or_default();
        headers.push(("x-cloudscheduler".into(), "true".into()));
        headers.push(("x-cloudscheduler-jobname".into(), job_id.into()));
        headers.push(("user-agent".into(), "Google-Cloud-Scheduler".into()));
        let email = |key: &str| target[key]["serviceAccountEmail"].as_str();
        let mut account = String::new();
        if let Some(a) = email("oidcToken") {
            account = a.to_string();
            let audience = target["oidcToken"]["audience"].as_str().unwrap_or(&url);
            let token = tokens::id_token(&self.host, &ctx.sandbox, a, audience, true);
            headers.push(("authorization".into(), format!("Bearer {token}")));
        } else if let Some(a) = email("oauthToken") {
            account = a.to_string();
            let scope = target["oauthToken"]["scope"]
                .as_str()
                .unwrap_or("https://www.googleapis.com/auth/cloud-platform");
            let (token, _) = tokens::issue(&self.host, a, scope);
            headers.push(("authorization".into(), format!("Bearer {token}")));
        }
        let body = target["body"]
            .as_str()
            .and_then(|b| B64.decode(b).ok())
            .unwrap_or_default();
        let segment = |i| name.split('/').nth(i).unwrap_or_default().to_string();
        let method = match target["httpMethod"].as_str() {
            None | Some("HTTP_METHOD_UNSPECIFIED") => "POST",
            Some(m) => m,
        };
        outbound::send(
            &self.host,
            &ctx.sandbox,
            Outbound {
                method: method.to_string(),
                url,
                query: Vec::new(),
                headers,
                body: body.into(),
                account,
                project: segment(1),
                region: segment(3),
                origin: ResourceId::GcpName {
                    service: Some("cloudscheduler".into()),
                    path: name.to_string(),
                },
                timeout: Duration::from_secs(30),
                depth,
            },
        )
        .await
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn turn() -> std::sync::MutexGuard<'static, ()> {
    TURN.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[async_trait::async_trait]
impl ServiceFacade for CloudScheduler {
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
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        if meta.name.ends_with("IamPolicy") || meta.name.ends_with(".testIamPermissions") {
            let name = iam::resource_name(&input);
            let exists = self
                .generic
                .engine()
                .list_all_with_id_prefix(&ctx.sandbox, &name)
                .iter()
                .any(|r| r.id == name);
            if !exists {
                return Err(CloudError::new(
                    ErrorKind::NotFound,
                    format!("Resource '{name}' was not found"),
                )
                .with_code("NOT_FOUND"));
            }
            if let Some(out) = iam::serve_policy_op(&self.host, ctx, meta.name, &name, &input) {
                return out;
            }
        }
        let action = meta.name.rsplit('.').next().unwrap_or_default();
        if meta.crud.is_none()
            && !meta.name.ends_with("IamPolicy")
            && !meta.name.ends_with("Permissions")
        {
            let name = iam::resource_name(&input);
            let get = gen::OPS
                .iter()
                .find(|o| o.name == "projects.locations.jobs.get")
                .ok_or_else(|| CloudError::internal("get op"))?;
            let ty = get.crud.map(|c| c.resource).unwrap_or_default();
            let engine = self.generic.engine();
            let mut rec = engine.get(&ctx.sandbox, ty, &name).ok_or_else(|| {
                CloudError::new(
                    ErrorKind::NotFound,
                    format!("Resource '{name}' was not found"),
                )
                .with_code("NOT_FOUND")
            })?;
            let mut body = rec.body.clone();
            if action == "run" {
                self.attempt(ctx, &name, &mut body, outbound::next_depth(&input))
                    .await?;
                // The target may have changed the job, or deleted it.
                let Some(now) = engine.get(&ctx.sandbox, ty, &name) else {
                    return self.generic.serve_now(ctx, get, input);
                };
                let ran = std::mem::replace(&mut body, now.body.clone());
                body["lastAttemptTime"] = ran["lastAttemptTime"].clone();
                body["status"] = ran["status"].clone();
                rec = now;
            }
            let _turn = turn();
            match action {
                "pause" => body["state"] = json!("PAUSED"),
                "resume" => body["state"] = json!("ENABLED"),
                "run" => {}
                _ => return Err(CloudError::not_implemented("cloudscheduler", meta.name)),
            }
            engine.rewrite(&ctx.sandbox, rec, body)?;
            return self.generic.serve_now(ctx, get, input);
        }
        let _turn = turn();
        self.generic.serve_now(ctx, meta, input)
    }
}
