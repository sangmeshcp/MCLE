#![forbid(unsafe_code)]
//! Azure OpenAI chat completions, completions, embeddings, images and audio.

#[path = "../gen/mod.rs"]
pub mod gen;

mod extra;
mod request;
mod response;

use mcle_engine_aigateway::{AiEngine, HOP_HEADER, MAX_REQUEST_BYTES};
use mcle_engine_crud::CrudEngine;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{Map, Value};
use std::sync::Arc;

const ACCOUNTS: &str = "/providers/microsoft.cognitiveservices/accounts/";

pub struct OpenAi {
    host: Host,
    ai: AiEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(OpenAi {
        host: host.clone(),
        ai: AiEngine::new(host),
    })
}

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg).with_code("BadRequest")
}

/// Azure's error code for a failure that names none.
fn coded(mut e: CloudError) -> CloudError {
    if e.code.is_empty() {
        e.code = match e.http_status {
            400 => "BadRequest",
            401 => "401",
            403 => "PermissionDenied",
            404 => "NotFound",
            429 => "429",
            503 => "ServiceUnavailable",
            _ => "InternalServerError",
        }
        .to_string();
    }
    e
}

fn mark(out: OpOutput, stubbed: bool) -> OpOutput {
    if stubbed {
        out.with_header("x-mcle-stub", "true")
    } else {
        out
    }
}

/// The request body, refusing members that would otherwise be ignored.
fn body(input: &OpInput, known: &[&str]) -> Result<Map<String, Value>, CloudError> {
    if input.raw.len() > MAX_REQUEST_BYTES {
        return Err(invalid("the request is larger than 4 MiB"));
    }
    let v: Value = serde_json::from_slice(&input.raw)
        .map_err(|e| invalid(format!("malformed request body: {e}")))?;
    let Value::Object(o) = v else {
        return Err(invalid("the request body must be an object"));
    };
    if let Some((k, _)) = o
        .iter()
        .find(|(k, v)| !known.contains(&k.as_str()) && !v.is_null())
    {
        return Err(invalid(format!(
            "MCLE does not support the `{k}` parameter"
        )));
    }
    Ok(o)
}

impl OpenAi {
    /// The model behind `deployment`. When the host names a Cognitive Services account that
    /// MCLE holds, the deployment must be one of its; otherwise the name is the model.
    fn model(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        deployment: &str,
    ) -> Result<String, CloudError> {
        let host = input
            .header("host")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let host = host.split(':').next().unwrap_or_default();
        let label = [".openai.azure.com", ".cognitiveservices.azure.com"]
            .iter()
            .find_map(|s| host.strip_suffix(s));
        let Some(label) = label else {
            return Ok(deployment.to_string());
        };
        let records = CrudEngine::new(&self.host).list_all_with_id_prefix(&ctx.sandbox, "/");
        let account = records.iter().find(|r| {
            let id = r.id.to_ascii_lowercase();
            id.split_once(ACCOUNTS).is_some_and(|(_, name)| {
                !name.contains('/')
                    && (name == label
                        || r.body["properties"]["customSubDomainName"]
                            .as_str()
                            .is_some_and(|d| d.eq_ignore_ascii_case(label)))
            })
        });
        let Some(account) = account else {
            return Ok(deployment.to_string());
        };
        let wanted = format!("{}/deployments/{deployment}", account.id);
        records
            .iter()
            .find(|r| r.id.eq_ignore_ascii_case(&wanted))
            .and_then(|r| r.body["properties"]["model"]["name"].as_str())
            .map(str::to_string)
            .ok_or_else(|| {
                CloudError::new(
                    ErrorKind::NotFound,
                    "The API deployment for this resource does not exist.",
                )
                .with_code("DeploymentNotFound")
            })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for OpenAi {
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
        if input.header(HOP_HEADER).is_some() {
            return Err(invalid("MCLE_AI_URL points back at MCLE"));
        }
        let deployment = input.param("deployment-id").unwrap_or_default().to_string();
        let model = self.model(ctx, &input, &deployment)?;
        match name {
            "ImageGenerations_Create" => return self.images(&input),
            "Transcriptions_Create" => return self.transcription(&input, "transcribe"),
            "Translations_Create" => return self.transcription(&input, "translate"),
            _ => {}
        }
        let embedding = model.contains("embedding");
        if name == "embeddings_create" {
            // A name that says nothing about its model serves both.
            if !embedding && model != deployment {
                return Err(unsupported("embeddings"));
            }
            return self.embeddings(ctx, &input, &model).await;
        }
        if embedding {
            return Err(unsupported("chatCompletion"));
        }
        if name == "Completions_Create" {
            return self.completions(ctx, &input, &model).await;
        }
        self.chat(ctx, &input, &model).await
    }
}

fn unsupported(operation: &str) -> CloudError {
    invalid(format!(
        "The {operation} operation does not work with the specified model."
    ))
    .with_code("OperationNotSupported")
}
