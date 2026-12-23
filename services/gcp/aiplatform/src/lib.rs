#![forbid(unsafe_code)]
//! Vertex AI publisher models: `generateContent`, its stream, `predict` for embeddings and
//! `countTokens`.

#[path = "../gen/mod.rs"]
pub mod gen;

mod request;
mod response;

use mcle_engine_aigateway::{AiEngine, HOP_HEADER, MAX_REQUEST_BYTES};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{Map, Value};
use std::sync::Arc;

const EMBEDDERS: &[(&str, usize)] = &[
    ("gemini-embedding-001", 3072),
    ("text-embedding-004", 768),
    ("text-embedding-005", 768),
    ("text-multilingual-embedding-002", 768),
];

pub struct Vertex {
    ai: AiEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Vertex {
        ai: AiEngine::new(host),
    })
}

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg)
}

/// The request body as an object holding only `known` members.
fn body(input: &OpInput, known: &[&str]) -> Result<Map<String, Value>, CloudError> {
    if input.raw.len() > MAX_REQUEST_BYTES {
        return Err(invalid("Request payload size exceeds the limit: 4 MiB."));
    }
    let Value::Object(o) = request::camel(&input.body) else {
        return Err(invalid("The request body must be an object."));
    };
    only(&o, known)?;
    Ok(o)
}

/// Refuses members that would otherwise be ignored.
fn only(o: &Map<String, Value>, known: &[&str]) -> Result<(), CloudError> {
    match o
        .iter()
        .find(|(k, v)| !known.contains(&k.as_str()) && !v.is_null())
    {
        Some((k, _)) => Err(invalid(format!("MCLE does not support the field `{k}`."))),
        None => Ok(()),
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Vertex {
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
        let name = self.op_meta(op).name;
        let verb = name.rsplit('.').next().unwrap_or(name);
        if input.header(HOP_HEADER).is_some() {
            return Err(invalid("MCLE_AI_URL points back at MCLE"));
        }
        let model = input.param("modelsId").unwrap_or_default();
        let embedder = EMBEDDERS.iter().find(|(id, _)| *id == model);
        let google = input.param("publishersId") == Some("google");
        let known = google
            && match verb {
                "predict" => embedder.is_some(),
                "countTokens" => embedder.is_some() || model.starts_with("gemini-"),
                _ => model.starts_with("gemini-") && embedder.is_none(),
            };
        if !known {
            return Err(CloudError::new(
                ErrorKind::NotFound,
                format!("Publisher Model `{model}` was not found for this method."),
            ));
        }
        match verb {
            "generateContent" => self.generate(ctx, &input, model, false).await,
            "streamGenerateContent" => self.generate(ctx, &input, model, true).await,
            "predict" => {
                let size = embedder.map_or(0, |e| e.1);
                self.predict(ctx, &input, model, size).await
            }
            "countTokens" => response::count_tokens(&input, model),
            _ => Err(CloudError::not_implemented(&ctx.service, name)),
        }
    }
}
