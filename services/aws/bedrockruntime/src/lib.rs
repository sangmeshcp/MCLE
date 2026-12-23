#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod converse;
mod invoke;

use mcle_cloud_aws::bedrock::{self, Model};
use mcle_cloud_aws::eventstream;
use mcle_engine_aigateway::{AiEngine, ChatEvent, ChatRequest, HOP_HEADER, MAX_REQUEST_BYTES};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

pub struct BedrockRuntime {
    ai: AiEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(BedrockRuntime {
        ai: AiEngine::new(host),
    })
}

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg).with_code("ValidationException")
}

/// The object `v`, refusing members that would otherwise be ignored.
fn object<'a>(
    v: &'a Value,
    what: &str,
    known: &[&str],
) -> Result<&'a Map<String, Value>, CloudError> {
    let o = v
        .as_object()
        .ok_or_else(|| invalid(format!("{what} must be an object")))?;
    if let Some(k) = o
        .iter()
        .find(|(k, v)| !known.contains(&k.as_str()) && !v.is_null())
        .map(|(k, _)| k)
    {
        return Err(invalid(format!("MCLE does not emulate `{k}` in {what}")));
    }
    Ok(o)
}

fn parse(bytes: &[u8]) -> Result<Value, CloudError> {
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(invalid("the request is larger than 4 MiB"));
    }
    serde_json::from_slice(bytes).map_err(|e| invalid(format!("malformed request body: {e}")))
}

/// Bedrock's error code for a failure that names none.
fn code_for(e: &CloudError) -> &'static str {
    match e.http_status {
        400 => "ValidationException",
        403 => "AccessDeniedException",
        404 => "ResourceNotFoundException",
        408 => "ModelTimeoutException",
        424 => "ModelErrorException",
        429 => "ThrottlingException",
        503 => "ServiceUnavailableException",
        _ => "InternalServerException",
    }
}

fn coded(mut e: CloudError) -> CloudError {
    if e.code.is_empty() {
        e.code = code_for(&e).to_string();
    }
    e
}

/// Ends an event stream with the exception `e` names, or the nearest one the stream models.
fn exception(out: &mut Vec<u8>, e: CloudError) {
    let e = coded(e);
    let kind = match e.code.as_str() {
        "ThrottlingException" => "throttlingException",
        "ValidationException" => "validationException",
        "ServiceUnavailableException" => "serviceUnavailableException",
        "ModelStreamErrorException" | "ModelErrorException" => "modelStreamErrorException",
        "ModelTimeoutException" => "modelTimeoutException",
        _ => "internalServerException",
    };
    eventstream::exception(out, kind, &e.message);
}

fn stream(body: Vec<u8>) -> OpOutput {
    OpOutput {
        status: 200,
        headers: Vec::new(),
        body: Body::Bytes {
            content_type: eventstream::CONTENT_TYPE.into(),
            data: body.into(),
        },
    }
}

fn mark(out: OpOutput, stubbed: bool) -> OpOutput {
    if stubbed {
        out.with_header("x-mcle-stub", "true")
    } else {
        out
    }
}

fn model_of<'a>(
    input: &'a OpInput,
    scope: &Scope,
) -> Result<(&'a str, &'static Model), CloudError> {
    let id = input.param("modelId").unwrap_or_default();
    let Scope::Aws { region, account } = scope else {
        return Err(invalid("not an AWS request"));
    };
    match bedrock::resolve(id, region, account) {
        Some(m) => Ok((id, m)),
        None => Err(invalid("The provided model identifier is invalid.")),
    }
}

fn chat_model<'a>(
    input: &'a OpInput,
    scope: &Scope,
) -> Result<(&'a str, &'static Model), CloudError> {
    let (id, model) = model_of(input, scope)?;
    if model.is_embedding() {
        return Err(invalid(
            "This action doesn't support the model that you provided.",
        ));
    }
    Ok((id, model))
}

impl BedrockRuntime {
    async fn chat(
        &self,
        ctx: &RequestContext,
        request: ChatRequest,
    ) -> Result<(Vec<ChatEvent>, bool), CloudError> {
        let answer = self.ai.chat(&ctx.sandbox, request).await.map_err(coded)?;
        Ok((answer.value, answer.stubbed))
    }

    async fn converse(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        streaming: bool,
    ) -> Result<OpOutput, CloudError> {
        let (id, _) = chat_model(input, &ctx.scope)?;
        let body = parse(&input.raw)?;
        let request = converse::request(id, &body)?;
        let (events, stubbed) = self.chat(ctx, request).await?;
        let out = if streaming {
            stream(converse::stream(events))
        } else {
            let response = AiEngine::collect(events).map_err(coded)?;
            OpOutput::json(converse::response(&response))
        };
        Ok(mark(out, stubbed))
    }

    async fn count_tokens(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let (id, model) = chat_model(input, &ctx.scope)?;
        let body = parse(&input.raw)?;
        let body = object(&body, "the request", &["input"])?;
        let given = object(
            body.get("input").unwrap_or(&Value::Null),
            "input",
            &["converse", "invokeModel"],
        )?;
        let request = match (given.get("converse"), given.get("invokeModel")) {
            (Some(c), None) => converse::request(id, c)?,
            (None, Some(i)) => {
                let raw = i["body"]
                    .as_str()
                    .and_then(invoke::from_base64)
                    .ok_or_else(|| invalid("invokeModel.body must be base64"))?;
                invoke::chat_request(id, model, &parse(&raw)?)?
            }
            _ => {
                return Err(invalid(
                    "input takes exactly one of converse and invokeModel",
                ))
            }
        };
        request.check().map_err(coded)?;
        Ok(OpOutput::json(
            json!({"inputTokens": request.input_tokens()}),
        ))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for BedrockRuntime {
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
        for header in [
            "x-amzn-bedrock-guardrailidentifier",
            "x-amzn-bedrock-guardrailversion",
            "x-amzn-bedrock-service-tier",
        ] {
            if input.header(header).is_some() {
                return Err(invalid(format!(
                    "MCLE does not emulate the `{header}` header"
                )));
            }
        }
        match name {
            "Converse" => self.converse(ctx, &input, false).await,
            "ConverseStream" => self.converse(ctx, &input, true).await,
            "InvokeModel" => self.invoke(ctx, &input, false).await,
            "InvokeModelWithResponseStream" => self.invoke(ctx, &input, true).await,
            "CountTokens" => self.count_tokens(ctx, &input).await,
            _ => Err(CloudError::not_implemented(&ctx.service, name)),
        }
    }
}
