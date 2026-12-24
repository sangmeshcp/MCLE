#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_aws::bedrock::{self, Model, MODELS};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

/// The model catalog, which is the same in every region and account.
pub struct Bedrock;

pub fn facade(_host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Bedrock)
}

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg).with_code("ValidationException")
}

/// An ARN that names no resource of this region and account.
fn bad_identifier() -> CloudError {
    invalid("The provided model identifier is invalid.")
}

fn missing() -> CloudError {
    CloudError::not_found("Could not resolve the foundation model from the model identifier.")
        .with_code("ResourceNotFoundException")
}

fn model_arn(region: &str, m: &Model) -> String {
    format!("arn:aws:bedrock:{region}::foundation-model/{}", m.id)
}

fn details(region: &str, m: &Model) -> Value {
    let output = if m.is_embedding() {
        "EMBEDDING"
    } else {
        "TEXT"
    };
    let inferences = if m.profile {
        json!(["ON_DEMAND", "INFERENCE_PROFILE"])
    } else {
        json!(["ON_DEMAND"])
    };
    json!({
        "modelArn": model_arn(region, m),
        "modelId": m.id,
        "modelName": m.name,
        "providerName": m.provider,
        "inputModalities": ["TEXT"],
        "outputModalities": [output],
        "responseStreamingSupported": !m.is_embedding(),
        "customizationsSupported": [],
        "inferenceTypesSupported": inferences,
        "modelLifecycle": {"status": "ACTIVE"},
    })
}

fn profile(region: &str, account: &str, id: &str, m: &Model) -> Value {
    let geo = id
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    json!({
        "inferenceProfileName": format!("{geo} {} {}", m.provider, m.name),
        "inferenceProfileArn":
            format!("arn:aws:bedrock:{region}:{account}:inference-profile/{id}"),
        "inferenceProfileId": id,
        "models": [{"modelArn": model_arn(region, m)}],
        "status": "ACTIVE",
        "type": "SYSTEM_DEFINED",
    })
}

fn profiles(region: &str, account: &str, input: &OpInput) -> Result<Value, CloudError> {
    let wanted = input.query("type").or_else(|| input.query("typeEquals"));
    let max = match input.query("maxResults") {
        None => 1000,
        Some(n) => n
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=1000).contains(n))
            .ok_or_else(|| invalid("maxResults must be between 1 and 1000"))?,
    };
    let from = match input.query("nextToken") {
        None => 0,
        Some(t) => t
            .parse::<usize>()
            .map_err(|_| invalid("Invalid nextToken"))?,
    };
    let geo = bedrock::geography(region);
    let all: Vec<Value> = match wanted {
        Some("APPLICATION") => Vec::new(),
        None | Some("SYSTEM_DEFINED") => MODELS
            .iter()
            .filter(|m| m.profile)
            .map(|m| profile(region, account, &format!("{geo}.{}", m.id), m))
            .collect(),
        Some(_) => return Err(invalid("typeEquals is SYSTEM_DEFINED or APPLICATION")),
    };
    let page: Vec<&Value> = all.iter().skip(from).take(max).collect();
    let mut out = json!({"inferenceProfileSummaries": page});
    let next = from.saturating_add(max);
    if next < all.len() {
        out["nextToken"] = json!(next.to_string());
    }
    Ok(out)
}

fn run(op: &str, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
    let Scope::Aws { account, region } = &ctx.scope else {
        return Err(CloudError::internal("not an AWS request"));
    };
    match op {
        "ListFoundationModels" => {
            let provider = input.query("byProvider");
            let output = input.query("byOutputModality");
            let inference = input.query("byInferenceType");
            let customization = input.query("byCustomizationType");
            let list: Vec<Value> = MODELS
                .iter()
                .map(|m| details(region, m))
                .filter(|d| {
                    let holds = |key: &str, v: &str| {
                        d[key].as_array().is_some_and(|a| a.iter().any(|x| x == v))
                    };
                    provider.is_none_or(|p| {
                        d["providerName"]
                            .as_str()
                            .is_some_and(|n| n.eq_ignore_ascii_case(p))
                    }) && output.is_none_or(|o| holds("outputModalities", o))
                        && inference.is_none_or(|i| holds("inferenceTypesSupported", i))
                        && customization.is_none_or(|c| holds("customizationsSupported", c))
                })
                .collect();
            Ok(json!({"modelSummaries": list}))
        }
        "GetFoundationModel" => {
            let id = input.param("modelIdentifier").unwrap_or_default();
            let model = match bedrock::named(id, region, account).ok_or_else(bad_identifier)? {
                bedrock::Named::Model(m) => MODELS.iter().find(|x| x.id == m),
                bedrock::Named::Profile(_) => None,
            }
            .ok_or_else(missing)?;
            Ok(json!({"modelDetails": details(region, model)}))
        }
        "ListInferenceProfiles" => profiles(region, account, input),
        "GetInferenceProfile" => {
            let named = input
                .param("inferenceProfileIdentifier")
                .unwrap_or_default();
            let Some(bedrock::Named::Profile(id)) = bedrock::named(named, region, account) else {
                return Err(if named.starts_with("arn:") {
                    bad_identifier()
                } else {
                    missing()
                });
            };
            let model = bedrock::profile_in(id, region).ok_or_else(missing)?;
            Ok(profile(region, account, id, model))
        }
        other => Err(CloudError::not_implemented(&ctx.service, other)),
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Bedrock {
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
        run(self.op_meta(op).name, ctx, &input).map(OpOutput::json)
    }
}
