#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::iam;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;

const KIND: &str = "denypolicies";

pub struct IamV2 {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(IamV2 { host: host.clone() })
}

fn err(kind: ErrorKind, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg)
}

/// `policies/cloudresourcemanager.googleapis.com%2Fprojects%2Fp/denypolicies[/id]`.
fn policy_name(attachment: &str, id: Option<&str>) -> String {
    let base = format!("policies/{}/{KIND}", attachment.replace('/', "%2F"));
    match id {
        Some(id) => format!("{base}/{id}"),
        None => base,
    }
}

impl IamV2 {
    fn now(&self) -> String {
        self.host.clock.now().format(&Rfc3339).unwrap_or_default()
    }

    fn etag(&self) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(self.host.ids.alnum(8))
    }

    /// A finished long-running operation carrying `policy`.
    fn operation(&self, ctx: &RequestContext, policy: &Value) -> Result<OpOutput, CloudError> {
        let name = format!(
            "{}/operations/{}",
            policy["name"].as_str().unwrap_or_default(),
            self.host.ids.uuid()
        );
        let mut response = policy.clone();
        response["@type"] = json!("type.googleapis.com/google.iam.v2.Policy");
        let op = json!({
            "name": name,
            "metadata": {
                "@type": "type.googleapis.com/google.iam.v2.PolicyOperationMetadata",
                "createTime": self.now(),
            },
            "done": true,
            "response": response,
        });
        iam::deny_store(&self.host).put(&ctx.sandbox, &name, &op)?;
        Ok(OpOutput::json(op))
    }

    fn check_kind(&self, input: &OpInput) -> Result<String, CloudError> {
        let attachment = input.param("policiesId").unwrap_or_default().to_string();
        if input.param("policiesId1") != Some(KIND) {
            return Err(err(
                ErrorKind::InvalidArgument,
                "Only the denypolicies kind is supported.",
            ));
        }
        if iam::attachment_project(&attachment).is_none() {
            return Err(err(
                ErrorKind::InvalidArgument,
                format!("Invalid attachment point: {attachment}"),
            ));
        }
        Ok(attachment)
    }

    fn validate_rules(policy: &Value) -> Result<(), CloudError> {
        for rule in policy["rules"].as_array().into_iter().flatten() {
            let r = &rule["denyRule"];
            let has = |k: &str| r[k].as_array().is_some_and(|a| !a.is_empty());
            if !has("deniedPrincipals") || !has("deniedPermissions") {
                return Err(err(
                    ErrorKind::InvalidArgument,
                    "A deny rule needs deniedPrincipals and deniedPermissions.",
                ));
            }
            for p in r["deniedPermissions"].as_array().into_iter().flatten() {
                if !p.as_str().is_some_and(|p| p.contains(".googleapis.com/")) {
                    return Err(err(
                        ErrorKind::InvalidArgument,
                        format!(
                            "Permission {p} is not in the format SERVICE_FQDN/RESOURCE.ACTION."
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    fn create(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let attachment = self.check_kind(input)?;
        let id = input.query("policyId").unwrap_or_default();
        if id.is_empty() {
            return Err(err(ErrorKind::InvalidArgument, "policyId is required."));
        }
        let name = policy_name(&attachment, Some(id));
        let store = iam::deny_store(&self.host);
        if store.get(&ctx.sandbox, &name).is_some() {
            return Err(err(
                ErrorKind::AlreadyExists,
                format!("Policy {name} already exists."),
            ));
        }
        Self::validate_rules(&input.body)?;
        let now = self.now();
        let mut policy = json!({
            "name": name,
            "uid": self.host.ids.uuid().to_string(),
            "kind": "DenyPolicy",
            "displayName": input.body.get("displayName").cloned().unwrap_or(json!("")),
            "annotations": input.body.get("annotations").cloned().unwrap_or(json!({})),
            "etag": self.etag(),
            "createTime": now,
            "updateTime": now,
            "rules": input.body.get("rules").cloned().unwrap_or(json!([])),
        });
        if let Some(a) = input.body.get("managingAuthority") {
            policy["managingAuthority"] = a.clone();
        }
        store.put(&ctx.sandbox, &name, &policy)?;
        self.operation(ctx, &policy)
    }

    fn existing(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<(String, Value), CloudError> {
        let attachment = self.check_kind(input)?;
        let name = policy_name(&attachment, input.param("policiesId2"));
        iam::deny_store(&self.host)
            .get(&ctx.sandbox, &name)
            .map(|p| (name.clone(), p))
            .ok_or_else(|| err(ErrorKind::NotFound, format!("Policy {name} not found.")))
    }

    fn check_etag(given: Option<&str>, current: &Value) -> Result<(), CloudError> {
        match given.filter(|e| !e.is_empty()) {
            Some(e) if Some(e) != current["etag"].as_str() => Err(CloudError::new(
                ErrorKind::Conflict,
                "The etag in the request does not match the current etag of the policy.",
            )
            .with_code("ABORTED")),
            _ => Ok(()),
        }
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for IamV2 {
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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        use gen::op::*;
        let store = iam::deny_store(&self.host);
        match op {
            POLICIES_CREATE_POLICY => self.create(ctx, &input),
            POLICIES_GET => self.existing(ctx, &input).map(|(_, p)| OpOutput::json(p)),
            POLICIES_LIST_POLICIES => {
                let prefix = format!("{}/", policy_name(&self.check_kind(&input)?, None));
                let policies: Vec<Value> = store
                    .list(&ctx.sandbox, &prefix)
                    .into_iter()
                    .filter(|(k, _)| !k.contains("/operations/"))
                    .map(|(_, mut p)| {
                        if let Some(o) = p.as_object_mut() {
                            o.remove("rules");
                        }
                        p
                    })
                    .collect();
                Ok(OpOutput::json(if policies.is_empty() {
                    json!({})
                } else {
                    json!({ "policies": policies })
                }))
            }
            POLICIES_UPDATE => {
                let (name, mut current) = self.existing(ctx, &input)?;
                Self::check_etag(input.body["etag"].as_str(), &current)?;
                Self::validate_rules(&input.body)?;
                for k in ["displayName", "annotations", "rules"] {
                    if let Some(v) = input.body.get(k) {
                        current[k] = v.clone();
                    }
                }
                current["etag"] = json!(self.etag());
                current["updateTime"] = json!(self.now());
                store.put(&ctx.sandbox, &name, &current)?;
                self.operation(ctx, &current)
            }
            POLICIES_DELETE => {
                let (name, mut current) = self.existing(ctx, &input)?;
                Self::check_etag(input.query("etag"), &current)?;
                store.delete(&ctx.sandbox, &name);
                current["deleteTime"] = json!(self.now());
                self.operation(ctx, &current)
            }
            POLICIES_OPERATIONS_GET => {
                let attachment = self.check_kind(&input)?;
                let name = format!(
                    "{}/operations/{}",
                    policy_name(&attachment, input.param("policiesId2")),
                    input.param("operationsId").unwrap_or_default()
                );
                store
                    .get(&ctx.sandbox, &name)
                    .map(OpOutput::json)
                    .ok_or_else(|| err(ErrorKind::NotFound, format!("Operation {name} not found.")))
            }
            _ => Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        }
    }
}
