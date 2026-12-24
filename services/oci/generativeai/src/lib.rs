#![forbid(unsafe_code)]
//! OCI Generative AI inference: `Chat` and `EmbedText`.

#[path = "../gen/mod.rs"]
pub mod gen;

mod chat;

use mcle_engine_aigateway::{estimate_tokens, AiEngine, HOP_HEADER, MAX_REQUEST_BYTES};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

pub struct GenerativeAi {
    host: Host,
    ai: AiEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(GenerativeAi {
        host: host.clone(),
        ai: AiEngine::new(host),
    })
}

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg).with_code("InvalidParameter")
}

/// `v` as an object holding only `known` members, so that nothing is silently ignored.
fn object<'a>(
    v: &'a Value,
    what: &str,
    known: &[&str],
) -> Result<&'a Map<String, Value>, CloudError> {
    let o = v
        .as_object()
        .ok_or_else(|| invalid(format!("{what} must be an object.")))?;
    match o
        .iter()
        .find(|(k, v)| !known.contains(&k.as_str()) && !v.is_null())
    {
        Some((k, _)) => Err(invalid(format!("MCLE does not support `{k}` in {what}."))),
        None => Ok(o),
    }
}

/// The model ID of an on-demand request body, after the members every request shares.
fn model<'a>(input: &'a OpInput, known: &[&str]) -> Result<&'a str, CloudError> {
    if input.raw.len() > MAX_REQUEST_BYTES {
        return Err(invalid("The request is larger than 4 MiB."));
    }
    let shared = ["compartmentId", "servingMode"];
    let known: Vec<&str> = known.iter().chain(&shared).copied().collect();
    object(&input.body, "the request", &known)?;
    if input.body_str("compartmentId").is_none() {
        return Err(invalid("compartmentId is required."));
    }
    let serving = &input.body["servingMode"];
    object(serving, "servingMode", &["servingType", "modelId"])?;
    if serving["servingType"] != "ON_DEMAND" {
        return Err(invalid("MCLE only supports ON_DEMAND serving."));
    }
    serving["modelId"]
        .as_str()
        .ok_or_else(|| invalid("servingMode.modelId is required."))
}

fn mark(out: OpOutput, stubbed: bool) -> OpOutput {
    if stubbed {
        out.with_header("x-mcle-stub", "true")
    } else {
        out
    }
}

impl GenerativeAi {
    async fn embed(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let model = model(
            input,
            &[
                "inputs",
                "truncate",
                "inputType",
                "outputDimensions",
                "isEcho",
            ],
        )?;
        if !model.starts_with("cohere.embed-") {
            return Err(invalid(format!("`{model}` is not an embedding model.")));
        }
        let size = if model.contains("light") {
            384
        } else if model.contains("v4") {
            1536
        } else {
            1024
        };
        let inputs: Vec<String> = input.body["inputs"]
            .as_array()
            .and_then(|a| {
                a.iter()
                    .map(|v| v.as_str().map(str::to_string))
                    .collect::<Option<_>>()
            })
            .ok_or_else(|| invalid("inputs must be a list of strings."))?;
        let dims = match &input.body["outputDimensions"] {
            Value::Null => size,
            v => v
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| model.contains("v4") && (1..=size).contains(n))
                .ok_or_else(|| invalid("outputDimensions is not supported for this request."))?,
        };
        let answer = self.ai.embed(&ctx.sandbox, model, &inputs, dims).await?;
        let tokens: u32 = inputs.iter().map(|i| estimate_tokens(i)).sum();
        let mut out = json!({
            "id": ctx.request_id,
            "embeddings": answer.value,
            "modelId": model,
            "modelVersion": "1.0",
            "usage": {"promptTokens": tokens, "totalTokens": tokens},
        });
        if input.body["isEcho"] == true {
            out["inputs"] = json!(inputs);
        }
        Ok(mark(OpOutput::json(out), answer.stubbed))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for GenerativeAi {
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
        if input.header(HOP_HEADER).is_some() {
            return Err(invalid("MCLE_AI_URL points back at MCLE."));
        }
        match self.op_meta(op).name {
            "Chat" => self.chat(ctx, &input).await,
            "EmbedText" => self.embed(ctx, &input).await,
            name => Err(CloudError::not_implemented(&ctx.service, name)),
        }
    }
}
