#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::iam;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::Body;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use std::sync::Arc;

const METADATA_TYPE: &str = "type.googleapis.com/google.cloud.vpcaccess.v1.OperationMetadata";

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg).with_code("INVALID_ARGUMENT")
}

fn valid_connector_id(id: &str) -> bool {
    (2..=24).contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && !id.ends_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn valid_slash28(cidr: &str) -> bool {
    let Some((ip, bits)) = cidr.split_once('/') else {
        return false;
    };
    bits == "28" && ip.parse::<std::net::Ipv4Addr>().is_ok()
}

fn int(body: &serde_json::Value, key: &str) -> Result<Option<i64>, CloudError> {
    match body.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .map(Some)
            .ok_or_else(|| invalid(format!("Field '{key}' must be an integer."))),
    }
}

fn check_scaling(body: &serde_json::Value, full: bool) -> Result<(), CloudError> {
    let (min_i, max_i) = (int(body, "minInstances")?, int(body, "maxInstances")?);
    let (min_t, max_t) = (int(body, "minThroughput")?, int(body, "maxThroughput")?);
    if min_i.is_some_and(|v| !(2..=9).contains(&v)) {
        return Err(invalid("minInstances must be between 2 and 9."));
    }
    if max_i.is_some_and(|v| !(3..=10).contains(&v)) {
        return Err(invalid("maxInstances must be between 3 and 10."));
    }
    if min_t.is_some_and(|v| !(200..=900).contains(&v) || v % 100 != 0) {
        return Err(invalid(
            "minThroughput must be a multiple of 100 from 200 through 900.",
        ));
    }
    if max_t.is_some_and(|v| !(300..=1000).contains(&v) || v % 100 != 0) {
        return Err(invalid(
            "maxThroughput must be a multiple of 100 from 300 through 1000.",
        ));
    }
    if full {
        if let (Some(lo), Some(hi)) = (min_i, max_i) {
            if lo >= hi {
                return Err(invalid("maxInstances must be greater than minInstances."));
            }
        }
        if let (Some(lo), Some(hi)) = (min_t, max_t) {
            if lo >= hi {
                return Err(invalid("maxThroughput must be greater than minThroughput."));
            }
        }
    }
    Ok(())
}

pub struct VpcAccess {
    generic: GenericCrudFacade,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(VpcAccess {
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

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for VpcAccess {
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
        match meta.name {
            "projects.locations.connectors.create" => {
                let id = input.query("connectorId").unwrap_or_default();
                if !valid_connector_id(id) {
                    return Err(invalid(format!("Invalid connector id '{id}'.")));
                }
                let body = &input.body;
                let has_subnet = body["subnet"]["name"]
                    .as_str()
                    .is_some_and(|n| !n.is_empty());
                if !has_subnet {
                    if body["network"].as_str().is_none_or(str::is_empty) {
                        return Err(invalid("Field 'network' is required."));
                    }
                    if !body["ipCidrRange"].as_str().is_some_and(valid_slash28) {
                        return Err(invalid("ipCidrRange must be a /28 IPv4 range."));
                    }
                }
                check_scaling(body, true)?;
            }
            "projects.locations.connectors.patch" => check_scaling(&input.body, false)?,
            _ => {}
        }
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        if meta.name != "projects.locations.connectors.get"
            && meta.name != "projects.locations.connectors.list"
        {
            if let Body::Json(doc) = &mut out.body {
                if let Some(m) = doc.get_mut("metadata").and_then(|m| m.as_object_mut()) {
                    m.entry("@type").or_insert(serde_json::json!(METADATA_TYPE));
                }
            }
        }
        Ok(out)
    }
}
