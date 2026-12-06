#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::ocid::{defaults, Kind, Ocids};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const APP: usize = 0;
const FUNCTION: usize = 1;

/// Core subnets, which an application's functions run in.
static SUBNET: Kind = Kind::new("Subnet", "Subnets", "subnetId", "subnet", "AVAILABLE");

static KINDS: [Kind; 2] = [
    Kind::new(
        "Application",
        "Applications",
        "applicationId",
        "fnapp",
        "ACTIVE",
    )
    .with_entity("application")
    .with_tombstone("DELETED"),
    Kind::new("Function", "Functions", "functionId", "fnfunc", "ACTIVE")
        .with_entity("function")
        .with_tombstone("DELETED"),
];

/// Functions: applications and the functions deployed in them.
pub struct Functions {
    ocids: Ocids,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Functions {
        ocids: Ocids::new(host),
    })
}

fn fill(kind: &Kind, b: &mut Map<String, Value>) -> Result<(), CloudError> {
    match kind.noun {
        "Application" => defaults(
            b,
            json!({"config": {}, "networkSecurityGroupIds": [], "syslogUrl": null, "traceConfig": {"isEnabled": false, "domainId": null}, "imagePolicyConfig": {"isPolicyEnabled": false, "keyDetails": []}, "shape": "GENERIC_X86", "securityAttributes": {}}),
        ),
        "Function" => defaults(
            b,
            json!({"config": {}, "memoryInMBs": 128, "timeoutInSeconds": 30, "traceConfig": {"isEnabled": false}, "provisionedConcurrencyConfig": {"strategy": "NONE"}, "sourceDetails": null, "detachedModeTimeoutInSeconds": null, "successDestination": null, "failureDestination": null}),
        ),
        _ => {}
    }
    Ok(())
}

impl Functions {
    /// Function images are not run; a synchronous call returns its request body.
    fn invoke(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let f = self.ocids.get(
            ctx,
            &KINDS[FUNCTION],
            input.param("functionId").unwrap_or_default(),
        )?;
        if f["lifecycleState"] != "ACTIVE" {
            return Err(CloudError::new(
                ErrorKind::Conflict,
                "The function is not in the ACTIVE state".to_string(),
            )
            .with_code("IncorrectState"));
        }
        let call = self.ocids.new_ocid(ctx, "fncall");
        if input
            .header("fn-invoke-type")
            .is_some_and(|t| t.eq_ignore_ascii_case("detached"))
        {
            return Ok(OpOutput::empty(202).with_header("fn-call-id", call));
        }
        let content_type = input
            .header("content-type")
            .unwrap_or("application/octet-stream")
            .to_string();
        Ok(OpOutput {
            status: 200,
            headers: vec![("fn-call-id".into(), call)],
            body: Body::Bytes {
                content_type,
                data: input.raw.clone(),
            },
        })
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if let Some(out) = self.ocids.serve_work_requests(ctx, op, input) {
            return out;
        }
        if op == "InvokeFunction" {
            return self.invoke(ctx, input);
        }
        let mut input = input.clone();
        match op {
            "CreateApplication" => {
                for subnet in input.body["subnetIds"].as_array().into_iter().flatten() {
                    self.ocids
                        .get(ctx, &SUBNET, subnet.as_str().unwrap_or_default())?;
                }
                self.ocids.refuse_duplicate(
                    ctx,
                    &KINDS[APP],
                    &input.body,
                    "displayName",
                    "compartmentId",
                )?;
            }
            "CreateFunction" => {
                self.ocids.inherit(
                    ctx,
                    &KINDS[APP],
                    &mut input.body,
                    "applicationId",
                    &["compartmentId"],
                )?;
                self.ocids.refuse_duplicate(
                    ctx,
                    &KINDS[FUNCTION],
                    &input.body,
                    "displayName",
                    "applicationId",
                )?;
                let id = self.ocids.new_ocid(ctx, KINDS[FUNCTION].ocid);
                let slug = &id[id.len() - 12..];
                let region = Ocids::region(ctx);
                input.body["id"] = json!(id);
                input.body["invokeEndpoint"] = json!(format!(
                    "https://{slug}.{region}.functions.oci.oraclecloud.com"
                ));
                let mut source = input.body["sourceDetails"].clone();
                if source.is_null() {
                    source = json!({"sourceType": "CONTAINER_IMAGE", "image": input.body["image"]});
                }
                if source["imageDigest"].is_null() {
                    source["imageDigest"] = input.body["imageDigest"].clone();
                }
                if source["imageDigest"].is_null() {
                    source["imageDigest"] = json!(format!("sha256:{}", &id[id.len() - 60..]));
                }
                input.body["image"] = source["image"].clone();
                input.body["imageDigest"] = source["imageDigest"].clone();
                input.body["sourceDetails"] = source;
            }
            "DeleteApplication" => {
                let id = input.param("applicationId").unwrap_or_default();
                self.ocids
                    .refuse_children(ctx, &KINDS[FUNCTION], "applicationId", id)?;
            }
            _ => {}
        }
        self.ocids
            .serve(ctx, &KINDS, op, &input, &fill)
            .unwrap_or_else(|| Err(CloudError::not_implemented("functions", op)))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Functions {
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
