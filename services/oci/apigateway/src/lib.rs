#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::ocid::{self, defaults, Kind, Ocids};
use mcle_sdk::io::Body;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const GATEWAY: usize = 0;
const DEPLOYMENT: usize = 1;

/// Core subnets gateways are placed in.
static SUBNET: Kind = Kind::new("Subnet", "Subnets", "subnetId", "subnet", "AVAILABLE");

static KINDS: [Kind; 4] = [
    Kind::new("Gateway", "Gateways", "gatewayId", "apigateway", "ACTIVE")
        .with_entity("gateway")
        .with_tombstone("DELETED"),
    Kind::new(
        "Deployment",
        "Deployments",
        "deploymentId",
        "apideployment",
        "ACTIVE",
    )
    .with_entity("deployment")
    .with_tombstone("DELETED"),
    Kind::new("Api", "Apis", "apiId", "api", "ACTIVE"),
    Kind::new(
        "Certificate",
        "Certificates",
        "certificateId",
        "apigatewaycertificate",
        "ACTIVE",
    ),
];

/// API Gateway: gateways and the API deployments they serve.
pub struct ApiGateway {
    ocids: Ocids,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(ApiGateway {
        ocids: Ocids::new(host),
    })
}

fn fill(kind: &Kind, b: &mut Map<String, Value>) -> Result<(), CloudError> {
    match kind.noun {
        "Gateway" => defaults(
            b,
            json!({"networkSecurityGroupIds": [], "certificateId": null, "responseCacheDetails": {"type": "NONE"}, "caBundles": [], "lifecycleDetails": null, "locks": []}),
        ),
        "Deployment" => defaults(b, json!({"lifecycleDetails": null, "locks": []})),
        "Api" => defaults(
            b,
            json!({"specificationType": "OpenAPI 3.0", "validationResults": [], "lifecycleDetails": "Valid", "locks": []}),
        ),
        "Certificate" => defaults(
            b,
            json!({"subjectNames": [], "intermediateCertificates": "", "lifecycleDetails": null, "locks": []}),
        ),
        _ => {}
    }
    Ok(())
}

/// An API's definition is returned only by `GetApiContent`.
fn hide_content(api: &mut Value) {
    if let Some(o) = api.as_object_mut() {
        o.remove("content");
    }
}

impl ApiGateway {
    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if let Some(out) = self.ocids.serve_work_requests(ctx, op, input) {
            return match op {
                "ListWorkRequestErrors" | "ListWorkRequestLogs" => {
                    out.map(|_| OpOutput::json(json!({"items": []})))
                }
                _ => out,
            };
        }
        let mut input = input.clone();
        match op {
            "CreateGateway" => {
                let subnet = self.ocids.get(
                    ctx,
                    &SUBNET,
                    input.body["subnetId"].as_str().unwrap_or_default(),
                )?;
                let id = self.ocids.new_ocid(ctx, KINDS[GATEWAY].ocid);
                let slug = &id[id.len() - 26..];
                let region = Ocids::region(ctx);
                let base = subnet["cidrBlock"].as_str().unwrap_or("10.0.0.0/24");
                let net = base.rsplit_once('.').map_or("10.0.0", |(n, _)| n);
                input.body["id"] = json!(id);
                input.body["hostname"] =
                    json!(format!("{slug}.apigateway.{region}.oci.customer-oci.com"));
                input.body["ipAddresses"] = json!([{"ipAddress": format!("{net}.50")}]);
            }
            "CreateDeployment" => {
                let gw = self.ocids.inherit(
                    ctx,
                    &KINDS[GATEWAY],
                    &mut input.body,
                    "gatewayId",
                    &["compartmentId"],
                )?;
                let prefix = input.body["pathPrefix"].as_str().unwrap_or("/").to_string();
                if self
                    .ocids
                    .all(ctx, &KINDS[DEPLOYMENT], None)
                    .iter()
                    .any(|d| d["gatewayId"] == gw["id"] && d["pathPrefix"] == prefix.as_str())
                {
                    return Err(ocid::conflict(format!(
                        "A deployment with path prefix {prefix} already exists on the gateway"
                    )));
                }
                input.body["endpoint"] = json!(format!(
                    "https://{}{prefix}",
                    gw["hostname"].as_str().unwrap_or_default()
                ));
            }
            "DeleteGateway" => {
                let id = input.param("gatewayId").unwrap_or_default();
                self.ocids
                    .refuse_children(ctx, &KINDS[DEPLOYMENT], "gatewayId", id)?;
            }
            "CreateCertificate" => {
                for field in ["certificate", "privateKey"] {
                    if input.body[field].as_str().is_none_or(str::is_empty) {
                        return Err(ocid::invalid(format!("{field} is required")));
                    }
                }
                // The private key is write-only, so it is not kept at all.
                if let Some(b) = input.body.as_object_mut() {
                    b.remove("privateKey");
                }
            }
            "CreateApi" => {
                let content = input.body["content"].as_str().unwrap_or_default();
                let kind = if content.contains("swagger") {
                    "Swagger 2.0"
                } else {
                    "OpenAPI 3.0"
                };
                input.body["specificationType"] = json!(kind);
                input.body["lifecycleDetails"] = json!("Valid");
            }
            "GetApiContent" => {
                let id = input.param("apiId").unwrap_or_default();
                let api = self.ocids.get(ctx, &KINDS[2], id)?;
                let content = api["content"]
                    .as_str()
                    .ok_or_else(|| ocid::not_found("Api content", id))?;
                return Ok(OpOutput {
                    status: 200,
                    headers: Vec::new(),
                    body: Body::Bytes {
                        content_type: "application/octet-stream".into(),
                        data: content.to_string().into(),
                    },
                });
            }
            _ => {}
        }
        let mut out = self
            .ocids
            .serve(ctx, &KINDS, op, &input, &fill)
            .unwrap_or_else(|| Err(CloudError::not_implemented("apigateway", op)))?;
        if op.ends_with("Api") || op.ends_with("Apis") {
            match &mut out.body {
                Body::Json(Value::Array(list)) => list.iter_mut().for_each(hide_content),
                Body::Json(api) => hide_content(api),
                _ => {}
            }
        }
        if matches!(
            op,
            "ListGateways" | "ListDeployments" | "ListApis" | "ListCertificates"
        ) {
            if let Body::Json(list @ Value::Array(_)) = &mut out.body {
                *list = json!({"items": list.take()});
            }
        }
        Ok(out)
    }
}

#[async_trait::async_trait]
impl ServiceFacade for ApiGateway {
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
        self.handle(ctx, meta.name, &input)
    }
}
