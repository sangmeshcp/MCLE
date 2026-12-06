#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::Engine as _;
use bytes::Bytes;
use mcle_engine_crud::CrudEngine;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::Body;
use mcle_sdk::{
    CloudAdapter, CloudError, CrudRecord, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const APP: &str = "appconfig_application";
const ENV: &str = "appconfig_environment";
const PROFILE: &str = "appconfig_profile";
const DEPLOYMENT: &str = "appconfig_deployment";

/// Serves the latest completed deployment that the AppConfig control plane recorded. Session
/// tokens carry the session itself, so polling needs no server-side state.
pub struct AppConfigData {
    crud: CrudEngine,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(AppConfigData {
        crud: CrudEngine::new(host),
        host: host.clone(),
    })
}

fn bad(msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg).with_code("BadRequestException")
}

fn missing(msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::NotFound, msg).with_code("ResourceNotFoundException")
}

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
}

/// A feature-flag document as the data plane serves it: each flag's value, by flag key.
fn flag_values(content: &[u8]) -> Vec<u8> {
    let Ok(doc) = serde_json::from_slice::<Value>(content) else {
        return content.to_vec();
    };
    let mut out = Map::new();
    for key in doc["flags"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, _)| k)
    {
        let v = doc["values"]
            .get(key)
            .cloned()
            .unwrap_or_else(|| json!({"enabled": false}));
        out.insert(key.clone(), v);
    }
    serde_json::to_vec(&out).unwrap_or_default()
}

impl AppConfigData {
    fn find(
        &self,
        ctx: &RequestContext,
        ty: &str,
        parent: &str,
        ident: &str,
    ) -> Option<CrudRecord> {
        self.crud
            .get(&ctx.sandbox, ty, &format!("{parent}/{ident}"))
            .or_else(|| {
                self.crud
                    .list(&ctx.sandbox, ty, parent)
                    .into_iter()
                    .find(|r| r.parent == parent && r.body["Name"] == ident)
            })
    }

    fn token(&self, session: &Value) -> String {
        let mut s = session.clone();
        s["n"] = json!(self.host.ids.hex(8));
        b64().encode(s.to_string())
    }

    fn start(&self, ctx: &RequestContext, b: &Value) -> Result<OpOutput, CloudError> {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        let s = |k: &str| b[k].as_str().unwrap_or_default().to_string();
        let base = format!("{account}/{region}");
        let app = self
            .find(ctx, APP, &base, &s("ApplicationIdentifier"))
            .ok_or_else(|| {
                missing(format!(
                    "Application {} not found",
                    s("ApplicationIdentifier")
                ))
            })?;
        let env = self
            .find(ctx, ENV, &app.id, &s("EnvironmentIdentifier"))
            .ok_or_else(|| {
                missing(format!(
                    "Environment {} not found",
                    s("EnvironmentIdentifier")
                ))
            })?;
        let profile = self
            .find(ctx, PROFILE, &app.id, &s("ConfigurationProfileIdentifier"))
            .ok_or_else(|| {
                missing(format!(
                    "Configuration profile {} not found",
                    s("ConfigurationProfileIdentifier")
                ))
            })?;
        let poll = match b["RequiredMinimumPollIntervalInSeconds"].as_u64() {
            Some(p) if !(15..=86400).contains(&p) => {
                return Err(bad(
                    "RequiredMinimumPollIntervalInSeconds must be between 15 and 86400.",
                ))
            }
            Some(p) => p,
            None => 60,
        };
        let session = json!({"env": env.id, "profile": profile.name, "seen": 0, "poll": poll});
        Ok(OpOutput::json_status(
            201,
            json!({"InitialConfigurationToken": self.token(&session)}),
        ))
    }

    fn latest(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let raw = input
            .query("configuration_token")
            .ok_or_else(|| bad("ConfigurationToken is required."))?;
        let mut session: Value = b64()
            .decode(raw)
            .ok()
            .and_then(|d| serde_json::from_slice(&d).ok())
            .filter(|v: &Value| v["env"].is_string())
            .ok_or_else(|| bad("Request includes an invalid or expired configuration token."))?;
        let env = session["env"].as_str().unwrap_or_default().to_string();
        let profile = session["profile"].as_str().unwrap_or_default().to_string();
        let deployed = self
            .crud
            .list(&ctx.sandbox, DEPLOYMENT, &env)
            .into_iter()
            .filter(|r| {
                r.parent == env
                    && r.body["ConfigurationProfileId"] == profile.as_str()
                    && r.body["State"] == "COMPLETE"
            })
            .max_by_key(|r| r.body["DeploymentNumber"].as_u64().unwrap_or(0))
            .ok_or_else(|| {
                missing("No deployment of the configuration profile to the environment was found.")
            })?;
        let number = deployed.body["DeploymentNumber"].as_u64().unwrap_or(0);
        let fresh = session["seen"].as_u64() != Some(number);
        session["seen"] = json!(number);
        let mut content_type = deployed.body["_content_type"]
            .as_str()
            .unwrap_or("application/octet-stream")
            .to_string();
        let mut data = Vec::new();
        if fresh {
            data = base64::engine::general_purpose::STANDARD
                .decode(deployed.body["_content"].as_str().unwrap_or_default())
                .unwrap_or_default();
            let flags = self
                .crud
                .get(
                    &ctx.sandbox,
                    PROFILE,
                    &format!("{}/{profile}", env.rsplit_once('/').map_or("", |p| p.0)),
                )
                .is_some_and(|p| p.body["Type"] == "AWS.AppConfig.FeatureFlags");
            if flags {
                data = flag_values(&data);
                content_type = "application/json".into();
            }
        }
        let mut out = OpOutput {
            status: 200,
            headers: Vec::new(),
            body: Body::Bytes {
                content_type: content_type.clone(),
                data: Bytes::from(data),
            },
        }
        .with_header("Next-Poll-Configuration-Token", self.token(&session))
        .with_header("Next-Poll-Interval-In-Seconds", session["poll"].to_string());
        if let Some(l) = deployed.body["VersionLabel"].as_str().filter(|_| fresh) {
            out = out.with_header("Version-Label", l);
        }
        Ok(out)
    }
}

#[async_trait::async_trait]
impl ServiceFacade for AppConfigData {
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
        match meta.name {
            "StartConfigurationSession" => self.start(ctx, &input.body),
            _ => self.latest(ctx, &input),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_become_values() {
        let doc = br#"{"flags":{"a":{"name":"a"},"b":{"name":"b"}},"values":{"a":{"enabled":true,"x":1}},"version":"1"}"#;
        let v: Value = serde_json::from_slice(&flag_values(doc)).unwrap_or_default();
        assert_eq!(
            v,
            json!({"a": {"enabled": true, "x": 1}, "b": {"enabled": false}})
        );
    }
}
