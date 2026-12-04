#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::{self, conflict, Kind, Records};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

static NAMESPACE: Kind = Kind::new("icr.namespace", "Namespace");

/// Registry hosts and the region each serves.
const REGISTRIES: [(&str, &str); 8] = [
    ("us", "us-south"),
    ("uk", "eu-gb"),
    ("de", "eu-de"),
    ("jp", "jp-tok"),
    ("jp2", "jp-osa"),
    ("au", "au-syd"),
    ("br", "br-sao"),
    ("ca", "ca-tor"),
];

pub struct ContainerRegistry {
    records: Records,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(ContainerRegistry {
        records: Records::new(host),
    })
}

fn header<'a>(input: &'a OpInput, name: &str) -> Option<&'a str> {
    input
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn valid(name: &str) -> bool {
    (4..=30).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// `(registry label, region)` of a request: `us.icr.io` is `("us", "us-south")`; the global
/// registry `icr.io` is `("global", "global")`.
fn registry(input: &OpInput) -> (String, String) {
    let host = header(input, "host").unwrap_or_default();
    let label = host
        .strip_suffix(".icr.io")
        .and_then(|h| h.rsplit('.').next());
    match label.and_then(|l| REGISTRIES.iter().find(|r| r.0 == l)) {
        Some((l, region)) => ((*l).into(), (*region).into()),
        None => ("global".into(), "global".into()),
    }
}

impl ContainerRegistry {
    fn mine(&self, ctx: &RequestContext, reg: &str) -> Vec<Value> {
        let (account, _, _) = records::scope(ctx);
        self.records
            .all(ctx, &NAMESPACE)
            .into_iter()
            .filter(|n| n["_registry"] == reg && n["account"] == account.as_str())
            .collect()
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        op: &str,
    ) -> Result<OpOutput, CloudError> {
        let (reg, region) = registry(input);
        let name = input.param("name").unwrap_or_default().to_string();
        let key = format!("{reg}/{name}");
        let view = |n: &Value| {
            let mut n = n.clone();
            if let Some(m) = n.as_object_mut() {
                m.retain(|k, _| !k.starts_with('_'));
            }
            n
        };
        match op {
            "list_namespaces" => Ok(OpOutput::json(json!(self
                .mine(ctx, &reg)
                .iter()
                .map(|n| n["name"].clone())
                .collect::<Vec<_>>()))),
            "list_namespace_details" => Ok(OpOutput::json(json!(self
                .mine(ctx, &reg)
                .iter()
                .map(view)
                .collect::<Vec<_>>()))),
            "create_namespace" => {
                if !valid(&name) {
                    return Err(records::invalid(
                        "Namespace names are 4-30 lowercase letters, digits, - or _",
                    )
                    .with_code("CRG0002E"));
                }
                let (account, rg, _) = records::scope(ctx);
                if let Some(n) = self.records.find(ctx, &NAMESPACE, &key) {
                    return if n["account"] == account.as_str() {
                        Ok(OpOutput::json(json!({"namespace": name, "crn": n["crn"]})))
                    } else {
                        Err(
                            conflict(format!("The namespace {name} is owned by another account"))
                                .with_code("CRG0004E"),
                        )
                    };
                }
                let now = self.records.now();
                let crn = records::crn(ctx, "container-registry", &region, "", "namespace", &name);
                let n = json!({
                    "name": name, "account": account, "crn": crn,
                    "resource_group": header(input, "x-auth-resource-group").unwrap_or(&rg),
                    "created_date": now, "updated_date": now, "resource_created_date": now,
                    "_registry": reg,
                });
                self.records.create(ctx, &NAMESPACE, &key, n)?;
                Ok(OpOutput::json_status(
                    201,
                    json!({"namespace": name, "crn": crn}),
                ))
            }
            "assign_namespace" => {
                let rg = header(input, "x-auth-resource-group")
                    .ok_or_else(|| records::invalid("X-Auth-Resource-Group is required"))?
                    .to_string();
                self.mine(ctx, &reg)
                    .iter()
                    .find(|n| n["name"] == name.as_str())
                    .ok_or_else(|| not_found("Namespace", &name))?;
                let now = self.records.now();
                let n = self.records.patch(ctx, &NAMESPACE, &key, &json!({"resource_group": rg, "updated_date": now, "resource_created_date": now}))?;
                Ok(OpOutput::json(json!({"namespace": name, "crn": n["crn"]})))
            }
            "delete_namespace" => {
                self.mine(ctx, &reg)
                    .iter()
                    .find(|n| n["name"] == name.as_str())
                    .ok_or_else(|| not_found("Namespace", &name))?;
                self.records.delete(ctx, &NAMESPACE, &key)?;
                Ok(OpOutput::empty(204))
            }
            _ => Err(CloudError::not_implemented("containerregistry", op)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for ContainerRegistry {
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
        self.handle(ctx, &input, meta.name)
    }
}
