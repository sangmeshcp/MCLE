#![forbid(unsafe_code)]
//! watsonx.ai inference: chat, text generation, embeddings and the model list.

#[path = "../gen/mod.rs"]
pub mod gen;

mod request;
mod response;

use mcle_engine_aigateway::{estimate_tokens, AiEngine, HOP_HEADER, MAX_REQUEST_BYTES};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const CHAT_MODELS: &[&str] = &[
    "ibm/granite-3-8b-instruct",
    "ibm/granite-4-h-small",
    "meta-llama/llama-3-3-70b-instruct",
    "mistralai/mistral-medium-2505",
    "mistralai/mistral-small-3-1-24b-instruct-2503",
    "openai/gpt-oss-120b",
];

const EMBEDDERS: &[(&str, usize)] = &[
    ("ibm/granite-embedding-107m-multilingual", 384),
    ("ibm/granite-embedding-278m-multilingual", 768),
    ("ibm/slate-125m-english-rtrvr-v2", 768),
    ("ibm/slate-30m-english-rtrvr-v2", 384),
    ("intfloat/multilingual-e5-large", 1024),
    ("sentence-transformers/all-minilm-l6-v2", 384),
];

pub struct Watsonx {
    host: Host,
    ai: AiEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Watsonx {
        host: host.clone(),
        ai: AiEngine::new(host),
    })
}

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg).with_code("invalid_request_entity")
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

/// The model of a request body, after the members every request shares.
fn model<'a>(input: &'a OpInput, known: &[&str]) -> Result<&'a str, CloudError> {
    if input.raw.len() > MAX_REQUEST_BYTES {
        return Err(invalid("The request is larger than 4 MiB."));
    }
    let shared = ["model_id", "project_id", "space_id"];
    let known: Vec<&str> = known.iter().chain(&shared).copied().collect();
    object(&input.body, "the request", &known)?;
    if input.body_str("project_id").is_none() && input.body_str("space_id").is_none() {
        return Err(invalid("project_id or space_id is required."));
    }
    input
        .body_str("model_id")
        .ok_or_else(|| invalid("model_id is required."))
}

fn not_supported(model: &str) -> CloudError {
    CloudError::new(
        mcle_sdk::error::ErrorKind::NotFound,
        format!("Model '{model}' is not supported for this operation."),
    )
    .with_code("model_not_supported")
}

fn mark(out: OpOutput, stubbed: bool) -> OpOutput {
    if stubbed {
        out.with_header("x-mcle-stub", "true")
    } else {
        out
    }
}

fn model_list(input: &OpInput) -> OpOutput {
    let spec = |id: &str, function: &str| {
        json!({"model_id": id, "label": id.rsplit('/').next(),
               "provider": id.split('/').next(), "functions": [{"id": function}],
               "lifecycle": [{"id": "available"}], "model_limits": {"max_sequence_length": 131072}})
    };
    let filter = input.query("filters").unwrap_or_default();
    let chat = CHAT_MODELS
        .iter()
        .flat_map(|id| [spec(id, "text_chat"), spec(id, "text_generation")]);
    let embed = EMBEDDERS.iter().map(|(id, _)| spec(id, "embedding"));
    let mut models: Vec<Value> = Vec::new();
    for m in chat.chain(embed) {
        let function = m["functions"][0]["id"].as_str().unwrap_or_default();
        if filter.contains("function_") && !filter.contains(&format!("function_{function}")) {
            continue;
        }
        match models.iter_mut().find(|x| x["model_id"] == m["model_id"]) {
            Some(x) => {
                if let Some(f) = x["functions"].as_array_mut() {
                    f.push(m["functions"][0].clone());
                }
            }
            None => models.push(m),
        }
    }
    OpOutput::json(json!({"total_count": models.len(), "limit": 200, "resources": models}))
}

impl Watsonx {
    async fn embed(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let model = model(input, &["inputs", "parameters"])?;
        let Some(&(_, dims)) = EMBEDDERS.iter().find(|(id, _)| *id == model) else {
            return Err(not_supported(model));
        };
        let inputs: Vec<String> = input.body["inputs"]
            .as_array()
            .and_then(|a| {
                a.iter()
                    .map(|v| v.as_str().map(str::to_string))
                    .collect::<Option<_>>()
            })
            .ok_or_else(|| invalid("inputs must be a list of strings."))?;
        let mut echo = false;
        if let Some(p) = input.body.get("parameters").filter(|p| !p.is_null()) {
            object(
                p,
                "parameters",
                &["truncate_input_tokens", "return_options"],
            )?;
            echo = p["return_options"]["input_text"] == true;
        }
        let answer = self.ai.embed(&ctx.sandbox, model, &inputs, dims).await?;
        let results: Vec<Value> = answer
            .value
            .iter()
            .zip(&inputs)
            .map(|(v, text)| {
                let mut one = json!({"embedding": v});
                if echo {
                    one["input"] = json!({"text": text});
                }
                one
            })
            .collect();
        let tokens: u32 = inputs.iter().map(|i| estimate_tokens(i)).sum();
        Ok(mark(
            OpOutput::json(json!({
                "model_id": model,
                "created_at": mcle_cloud_ibm::ts(self.host.clock.now()),
                "results": results,
                "input_token_count": tokens,
            })),
            answer.stubbed,
        ))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Watsonx {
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
            "text_chat" => self.chat(ctx, &input, false).await,
            "text_chat_stream" => self.chat(ctx, &input, true).await,
            "text_generation" => self.generate(ctx, &input, false).await,
            "text_generation_stream" => self.generate(ctx, &input, true).await,
            "text_embeddings" => self.embed(ctx, &input).await,
            "list_foundation_model_specs" => Ok(model_list(&input)),
            // Every ID exists. `compute` is left out: the client reads its first entry.
            "get_space" => {
                let id = input.param("space_id").unwrap_or_default();
                Ok(OpOutput::json(json!({
                    "metadata": {"id": id},
                    "entity": {"name": id, "status": {"state": "active"}},
                })))
            }
            "get_project" => {
                let id = input.param("project_id").unwrap_or_default();
                Ok(OpOutput::json(json!({
                    "metadata": {"guid": id},
                    "entity": {"name": id, "storage": {"type": "bmcos_object_storage"}},
                })))
            }
            name => Err(CloudError::not_implemented(&ctx.service, name)),
        }
    }
}
