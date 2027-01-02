#![forbid(unsafe_code)]
//! Service Directory: namespaces, services and their endpoints, and resolving a service.

#[allow(clippy::all)]
#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::aip::{self, invalid, Kind, Records, Rules};
use mcle_cloud_gcp::{iam, lists};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::net::IpAddr;
use std::sync::Arc;

const fn kind(collection: &'static str, id_query: &'static str) -> Kind {
    Kind {
        collection,
        id_query,
        lro: None,
        // A service's endpoints are answered by `resolve` only.
        output_only: &["uid", "endpoints"],
        immutable: &[],
        timestamps: false,
    }
}

static KINDS: [Kind; 3] = [
    kind("namespaces", "namespaceId"),
    kind("services", "serviceId"),
    kind("endpoints", "endpointId"),
];

struct Directory {
    records: Records,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Directory {
        records: Records::new(
            host,
            "gcp-servicedirectory",
            "gcp-servicedirectory-operations",
            "google.cloud.servicedirectory.v1",
        ),
        host: host.clone(),
    })
}

/// A map of strings whose keys and values come to at most `limit` characters.
fn check_map(map: &Value, field: &str, limit: usize) -> Result<(), CloudError> {
    if map.is_null() {
        return Ok(());
    }
    let length = map.as_object().and_then(|o| {
        o.iter()
            .try_fold(0, |n, (k, v)| Some(n + k.len() + v.as_str()?.len()))
    });
    match length {
        Some(n) if n <= limit => Ok(()),
        Some(_) => Err(invalid(format!(
            "`{field}` is limited to {limit} characters."
        ))),
        None => Err(invalid(format!("`{field}` must map strings to strings."))),
    }
}

fn check(kind: &Kind, body: &Value) -> Result<(), CloudError> {
    match kind.collection {
        "namespaces" => check_map(&body["labels"], "labels", 8192),
        "services" => check_map(&body["annotations"], "annotations", 2000),
        _ => {
            check_map(&body["annotations"], "annotations", 512)?;
            let address = &body["address"];
            if !address.is_null()
                && address
                    .as_str()
                    .and_then(|a| a.parse::<IpAddr>().ok())
                    .is_none()
            {
                return Err(invalid("`address` must be an IPv4 or IPv6 address."));
            }
            let port = &body["port"];
            if !port.is_null() && !port.as_u64().is_some_and(|p| p <= 65535) {
                return Err(invalid("`port` must be between 0 and 65535."));
            }
            Ok(())
        }
    }
}

impl Rules for Directory {
    fn create(
        &self,
        _ctx: &RequestContext,
        kind: &Kind,
        name: &str,
        body: &mut Value,
    ) -> Result<(), CloudError> {
        aip::check_id(name.rsplit('/').next().unwrap_or_default())?;
        check(kind, body)?;
        body["uid"] = json!(self.host.ids.uuid());
        Ok(())
    }

    fn update(
        &self,
        _ctx: &RequestContext,
        kind: &Kind,
        _name: &str,
        _old: &Value,
        new: &mut Value,
    ) -> Result<(), CloudError> {
        check(kind, new)
    }

    /// A namespace takes its services with it, and a service its endpoints.
    fn delete(
        &self,
        ctx: &RequestContext,
        _kind: &Kind,
        name: &str,
        _input: &OpInput,
    ) -> Result<(), CloudError> {
        let sb = &ctx.sandbox;
        let mut below = self.records.list(sb, &format!("{name}/services"));
        below.extend(
            self.records
                .list(sb, &format!("{name}/services/-/endpoints")),
        );
        below.extend(self.records.list(sb, &format!("{name}/endpoints")));
        for (child, _) in below {
            self.records.remove(sb, &child);
            iam::remove_names(&self.host, sb, &child);
        }
        iam::remove_names(&self.host, sb, name);
        Ok(())
    }
}

impl Directory {
    fn resolve(
        &self,
        ctx: &RequestContext,
        name: &str,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let mut service = self.records.require(sb, name)?;
        let max = match &body["maxEndpoints"] {
            Value::Null => 25,
            v => v
                .as_u64()
                .filter(|n| (1..=100).contains(n))
                .ok_or_else(|| invalid("`maxEndpoints` must be between 1 and 100."))?
                as usize,
        };
        let filter = body["endpointFilter"].as_str().unwrap_or_default();
        let mut endpoints = Vec::new();
        for (_, endpoint) in self.records.list(sb, &format!("{name}/endpoints")) {
            if filter.is_empty() || lists::matches(&endpoint, filter)? {
                endpoints.push(endpoint);
            }
        }
        endpoints.truncate(max);
        service["endpoints"] = json!(endpoints);
        Ok(OpOutput::json(json!({ "service": service })))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Directory {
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
        let op = meta.name;
        if op.ends_with("IamPolicy") || op.ends_with(".testIamPermissions") {
            let name = iam::resource_name(&input);
            self.records.require(&ctx.sandbox, &name)?;
            return iam::serve_policy_op(&self.host, ctx, op, &name, &input)
                .unwrap_or_else(|| Err(CloudError::not_implemented("servicedirectory", op)));
        }
        if op.ends_with(".resolve") {
            return self.resolve(ctx, &aip::name_of(op, &input), &input.body);
        }
        let collection = op.rsplit('.').nth(1).unwrap_or_default();
        match KINDS.iter().find(|k| k.collection == collection) {
            Some(kind) => self.records.serve(ctx, op, &input, kind, self),
            None => Err(CloudError::not_implemented("servicedirectory", op)),
        }
    }
}
