//! `InvokeModel` and `InvokeModelWithResponseStream`: one body shape per model family.

use crate::converse::{self, number, tokens, tool_name};
use crate::BedrockRuntime;
use crate::{chat_model, coded, exception, invalid, mark, model_of, object, parse, stream};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mcle_cloud_aws::bedrock::{Family, Model};
use mcle_cloud_aws::eventstream;
use mcle_engine_aigateway::{
    estimate_tokens, response_id, AiEngine, ChatEvent, ChatRequest, ChatResponse, Part, Role,
    StopReason, ToolChoice, ToolDef, Turn,
};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

pub(crate) fn from_base64(s: &str) -> Option<Vec<u8>> {
    B64.decode(s).ok()
}

fn text<'a>(v: &'a Value, what: &str) -> Result<&'a str, CloudError> {
    v.as_str()
        .ok_or_else(|| invalid(format!("{what} is required and must be a string")))
}

fn strings(v: &Value, what: &str) -> Result<Vec<String>, CloudError> {
    match v {
        Value::Null => Ok(Vec::new()),
        Value::Array(a) => a
            .iter()
            .map(|s| text(s, what).map(str::to_string))
            .collect(),
        _ => Err(invalid(format!("{what} must be a list"))),
    }
}

fn user(model: &str, prompt: &str) -> ChatRequest {
    ChatRequest {
        model: model.to_string(),
        turns: vec![Turn {
            role: Role::User,
            parts: vec![Part::Text(prompt.to_string())],
        }],
        ..ChatRequest::default()
    }
}

/// A string, or a list of Anthropic content blocks.
fn anthropic_parts(content: &Value) -> Result<Vec<Part>, CloudError> {
    if let Some(s) = content.as_str() {
        return Ok(vec![Part::Text(s.to_string())]);
    }
    let blocks = content
        .as_array()
        .ok_or_else(|| invalid("content must be a string or a list"))?;
    blocks
        .iter()
        .map(|b| match b["type"].as_str() {
            Some("text") => {
                object(b, "a text block", &["type", "text"])?;
                Ok(Part::Text(text(&b["text"], "text")?.to_string()))
            }
            Some("tool_use") => {
                object(b, "a tool_use block", &["type", "id", "name", "input"])?;
                Ok(Part::ToolCall {
                    id: text(&b["id"], "id")?.to_string(),
                    name: tool_name(text(&b["name"], "name")?)?,
                    arguments: b["input"].clone(),
                })
            }
            Some("tool_result") => {
                object(
                    b,
                    "a tool_result block",
                    &["type", "tool_use_id", "content", "is_error"],
                )?;
                Ok(Part::ToolResult {
                    id: text(&b["tool_use_id"], "tool_use_id")?.to_string(),
                    content: b["content"].clone(),
                    is_error: b["is_error"] == true,
                })
            }
            other => Err(invalid(format!(
                "MCLE does not emulate {} content",
                other.unwrap_or("untyped")
            ))),
        })
        .collect()
}

fn anthropic(model: &str, body: &Value) -> Result<ChatRequest, CloudError> {
    object(
        body,
        "the request",
        &[
            "anthropic_version",
            "max_tokens",
            "system",
            "messages",
            "tools",
            "tool_choice",
            "stop_sequences",
            "temperature",
            "top_p",
            "top_k",
            "metadata",
        ],
    )?;
    if body["anthropic_version"] != "bedrock-2023-05-31" {
        return Err(invalid("anthropic_version must be bedrock-2023-05-31"));
    }
    let mut r = ChatRequest {
        model: model.to_string(),
        max_tokens: Some(tokens(&body["max_tokens"])?),
        stop: strings(&body["stop_sequences"], "stop_sequences")?,
        temperature: number(body.get("temperature"), "temperature", 1.0)?,
        ..ChatRequest::default()
    };
    if !body["system"].is_null() {
        r.turns.push(Turn {
            role: Role::System,
            parts: anthropic_parts(&body["system"])?,
        });
    }
    for m in body["messages"]
        .as_array()
        .ok_or_else(|| invalid("messages must be a list"))?
    {
        object(m, "a message", &["role", "content"])?;
        let role = match m["role"].as_str() {
            Some("user") => Role::User,
            Some("assistant") => Role::Assistant,
            _ => return Err(invalid("a message's role is user or assistant")),
        };
        r.turns.push(Turn {
            role,
            parts: anthropic_parts(&m["content"])?,
        });
    }
    for t in body["tools"].as_array().into_iter().flatten() {
        object(t, "a tool", &["name", "description", "input_schema"])?;
        r.tools.push(ToolDef {
            name: tool_name(text(&t["name"], "a tool's name")?)?,
            description: t["description"].as_str().unwrap_or_default().to_string(),
            schema: t["input_schema"].clone(),
        });
    }
    let choice = &body["tool_choice"];
    if !choice.is_null() {
        r.tool_choice = match choice["type"].as_str() {
            Some("auto") => ToolChoice::Auto,
            Some("any") => ToolChoice::Any,
            Some("none") => ToolChoice::None,
            Some("tool") => ToolChoice::Named(text(&choice["name"], "tool_choice.name")?.into()),
            _ => return Err(invalid("tool_choice.type is auto, any, none or tool")),
        };
    }
    Ok(r)
}

/// The chat request in the body of a text model.
pub(crate) fn chat_request(
    id: &str,
    model: &Model,
    body: &Value,
) -> Result<ChatRequest, CloudError> {
    let r = match model.family {
        Family::Anthropic => anthropic(id, body)?,
        Family::Nova => {
            object(
                body,
                "the request",
                &[
                    "schemaVersion",
                    "messages",
                    "system",
                    "inferenceConfig",
                    "toolConfig",
                ],
            )?;
            let mut body = body.clone();
            if let Some(o) = body.as_object_mut() {
                o.remove("schemaVersion");
            }
            converse::request(id, &body)?
        }
        Family::TitanText => {
            object(body, "the request", &["inputText", "textGenerationConfig"])?;
            let mut r = user(id, text(&body["inputText"], "inputText")?);
            let c = &body["textGenerationConfig"];
            if !c.is_null() {
                object(
                    c,
                    "textGenerationConfig",
                    &["maxTokenCount", "stopSequences", "temperature", "topP"],
                )?;
                if !c["maxTokenCount"].is_null() {
                    r.max_tokens = Some(tokens(&c["maxTokenCount"])?);
                }
                r.stop = strings(&c["stopSequences"], "stopSequences")?;
                r.temperature = number(c.get("temperature"), "temperature", 1.0)?;
            }
            r
        }
        Family::Llama => {
            object(
                body,
                "the request",
                &["prompt", "max_gen_len", "temperature", "top_p"],
            )?;
            let mut r = user(id, text(&body["prompt"], "prompt")?);
            if !body["max_gen_len"].is_null() {
                r.max_tokens = Some(tokens(&body["max_gen_len"])?);
            }
            r.temperature = number(body.get("temperature"), "temperature", 1.0)?;
            r
        }
        Family::MistralText => {
            object(
                body,
                "the request",
                &[
                    "prompt",
                    "max_tokens",
                    "stop",
                    "temperature",
                    "top_p",
                    "top_k",
                ],
            )?;
            let mut r = user(id, text(&body["prompt"], "prompt")?);
            if !body["max_tokens"].is_null() {
                r.max_tokens = Some(tokens(&body["max_tokens"])?);
            }
            r.stop = strings(&body["stop"], "stop")?;
            r.temperature = number(body.get("temperature"), "temperature", 1.0)?;
            r
        }
        Family::ChatOnly | Family::TitanEmbed | Family::CohereEmbed => {
            return Err(invalid(
                "MCLE does not emulate InvokeModel bodies for this model; use Converse",
            ))
        }
    };
    Ok(r)
}

fn anthropic_stop(r: StopReason) -> &'static str {
    match r {
        StopReason::ContentFilter => "refusal",
        other => converse::stop_reason(other),
    }
}

fn completion(family: Family, r: StopReason) -> &'static str {
    let (end, length, filtered) = match family {
        Family::TitanText => ("FINISH", "LENGTH", "CONTENT_FILTERED"),
        _ => ("stop", "length", "content_filter"),
    };
    match r {
        StopReason::MaxTokens => length,
        StopReason::ContentFilter => filtered,
        StopReason::StopSequence if family == Family::TitanText => "STOP_CRITERIA_MET",
        _ => end,
    }
}

fn no_tools(r: &ChatResponse) -> Result<(), CloudError> {
    if r.parts.iter().any(|p| matches!(p, Part::ToolCall { .. })) {
        return Err(invalid("this model's body cannot carry a tool call"));
    }
    Ok(())
}

fn response(
    family: Family,
    model: &str,
    request_id: &str,
    r: &ChatResponse,
) -> Result<Value, CloudError> {
    let u = r.usage;
    Ok(match family {
        Family::Anthropic => {
            let content: Vec<Value> = r
                .parts
                .iter()
                .filter_map(|p| match p {
                    Part::Text(t) => Some(json!({"type": "text", "text": t})),
                    Part::ToolCall {
                        id,
                        name,
                        arguments,
                    } => Some(json!({"type": "tool_use", "id": id, "name": name,
                                     "input": arguments})),
                    Part::ToolResult { .. } => None,
                })
                .collect();
            json!({
                "id": format!("msg_bdrk_{request_id}"),
                "type": "message",
                "role": "assistant",
                "model": model,
                "content": content,
                "stop_reason": anthropic_stop(r.stop),
                "stop_sequence": null,
                "usage": {"input_tokens": u.input, "output_tokens": u.output},
            })
        }
        Family::Nova => converse::response(r),
        Family::TitanText => {
            no_tools(r)?;
            json!({
                "inputTextTokenCount": u.input,
                "results": [{"tokenCount": u.output, "outputText": r.text(),
                             "completionReason": completion(family, r.stop)}],
            })
        }
        Family::Llama => {
            no_tools(r)?;
            json!({
                "generation": r.text(),
                "prompt_token_count": u.input,
                "generation_token_count": u.output,
                "stop_reason": completion(family, r.stop),
            })
        }
        _ => {
            no_tools(r)?;
            json!({"outputs": [{"text": r.text(), "stop_reason": completion(family, r.stop)}]})
        }
    })
}

/// The JSON documents a streamed reply is made of, then the failure that ended it.
fn chunks(
    family: Family,
    model: &str,
    request_id: &str,
    input_tokens: u32,
    events: Vec<ChatEvent>,
) -> (Vec<Value>, Option<CloudError>) {
    if family == Family::Nova {
        let (list, failure) = converse::events(events);
        let list = list
            .into_iter()
            .map(|(k, v)| Value::Object([(k.to_string(), v)].into_iter().collect()))
            .collect();
        return (list, failure);
    }
    let mut out = Vec::new();
    let mut index = 0;
    let mut open: Option<Option<String>> = None;
    for event in events {
        match event {
            ChatEvent::Start if family == Family::Anthropic => out.push(json!({
                "type": "message_start",
                "message": {"id": format!("msg_bdrk_{request_id}"), "type": "message",
                            "role": "assistant", "model": model, "content": [],
                            "stop_reason": null, "stop_sequence": null,
                            "usage": {"input_tokens": input_tokens, "output_tokens": 0}},
            })),
            ChatEvent::Start => {}
            ChatEvent::Text(t) if family == Family::Anthropic => {
                if open.as_ref().is_some_and(Option::is_some) {
                    out.push(json!({"type": "content_block_stop", "index": index}));
                    index += 1;
                    open = None;
                }
                if open.is_none() {
                    out.push(json!({"type": "content_block_start", "index": index,
                                    "content_block": {"type": "text", "text": ""}}));
                    open = Some(None);
                }
                out.push(json!({"type": "content_block_delta", "index": index,
                                "delta": {"type": "text_delta", "text": t}}));
            }
            ChatEvent::Text(t) => out.push(match family {
                Family::TitanText => json!({"index": 0, "outputText": t, "completionReason": null}),
                Family::Llama => json!({"generation": t, "stop_reason": null}),
                _ => json!({"outputs": [{"text": t, "stop_reason": null}]}),
            }),
            ChatEvent::ToolCall {
                id,
                name,
                arguments,
            } if family == Family::Anthropic => {
                if open.as_ref() != Some(&Some(id.clone())) {
                    if open.is_some() {
                        out.push(json!({"type": "content_block_stop", "index": index}));
                        index += 1;
                    }
                    out.push(json!({"type": "content_block_start", "index": index,
                                    "content_block": {"type": "tool_use", "id": id,
                                                      "name": name, "input": {}}}));
                    open = Some(Some(id));
                }
                out.push(json!({"type": "content_block_delta", "index": index,
                                "delta": {"type": "input_json_delta",
                                          "partial_json": arguments}}));
            }
            ChatEvent::ToolCall { .. } => {
                return (
                    out,
                    Some(invalid("this model's body cannot carry a tool call")),
                )
            }
            ChatEvent::Stop { reason, usage } => {
                if family == Family::Anthropic {
                    if open.take().is_some() {
                        out.push(json!({"type": "content_block_stop", "index": index}));
                    }
                    out.push(json!({"type": "message_delta",
                                    "delta": {"stop_reason": anthropic_stop(reason),
                                              "stop_sequence": null},
                                    "usage": {"output_tokens": usage.output}}));
                    out.push(json!({"type": "message_stop"}));
                } else {
                    let reason = completion(family, reason);
                    out.push(match family {
                        Family::TitanText => json!({
                            "index": 0, "outputText": "", "completionReason": reason,
                            "inputTextTokenCount": usage.input,
                            "totalOutputTextTokenCount": usage.output,
                        }),
                        Family::Llama => json!({
                            "generation": "", "stop_reason": reason,
                            "prompt_token_count": usage.input,
                            "generation_token_count": usage.output,
                        }),
                        _ => json!({"outputs": [{"text": "", "stop_reason": reason}]}),
                    });
                }
                if let Some(last) = out.last_mut().and_then(Value::as_object_mut) {
                    last.insert(
                        "amazon-bedrock-invocationMetrics".into(),
                        json!({"inputTokenCount": usage.input,
                               "outputTokenCount": usage.output,
                               "invocationLatency": 0, "firstByteLatency": 0}),
                    );
                }
            }
            ChatEvent::Error(e) => return (out, Some(e)),
        }
    }
    (out, None)
}

fn counted(body: Value, input: u32, output: u32) -> OpOutput {
    OpOutput::json(body)
        .with_header("x-amzn-bedrock-input-token-count", input.to_string())
        .with_header("x-amzn-bedrock-output-token-count", output.to_string())
        .with_header("x-amzn-bedrock-invocation-latency", "0")
}

impl BedrockRuntime {
    async fn embedding(
        &self,
        ctx: &RequestContext,
        id: &str,
        model: &Model,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let (inputs, dims) = if model.family == Family::TitanEmbed {
            let v2 = model.id.ends_with("v2:0");
            let known: &[&str] = if v2 {
                &["inputText", "dimensions", "normalize", "embeddingTypes"]
            } else {
                &["inputText"]
            };
            object(body, "the request", known)?;
            let dims = match &body["dimensions"] {
                Value::Null => model.dimensions,
                v => match v.as_u64() {
                    Some(n @ (256 | 512 | 1024)) => n as usize,
                    _ => return Err(invalid("dimensions must be 256, 512 or 1024")),
                },
            };
            if body["normalize"] == false {
                return Err(invalid("MCLE only returns normalized embeddings"));
            }
            if !body["embeddingTypes"].is_null() && body["embeddingTypes"] != json!(["float"]) {
                return Err(invalid("MCLE only returns float embeddings"));
            }
            (
                vec![text(&body["inputText"], "inputText")?.to_string()],
                dims,
            )
        } else {
            object(
                body,
                "the request",
                &["texts", "input_type", "truncate", "embedding_types"],
            )?;
            text(&body["input_type"], "input_type")?;
            if !body["embedding_types"].is_null() && body["embedding_types"] != json!(["float"]) {
                return Err(invalid("MCLE only returns float embeddings"));
            }
            let texts = strings(&body["texts"], "texts")?;
            if texts.len() > 96 {
                return Err(invalid("at most 96 texts fit in one call"));
            }
            (texts, model.dimensions)
        };
        let answer = self
            .ai
            .embed(&ctx.sandbox, id, &inputs, dims)
            .await
            .map_err(coded)?;
        let tokens: u32 = inputs.iter().map(|i| estimate_tokens(i)).sum();
        let out = if model.family == Family::TitanEmbed {
            let vector = answer.value.into_iter().next().unwrap_or_default();
            let mut out = json!({"embedding": vector, "inputTextTokenCount": tokens});
            if model.id.ends_with("v2:0") {
                out["embeddingsByType"] = json!({"float": out["embedding"]});
            }
            out
        } else if body["embedding_types"].is_null() {
            json!({"id": ctx.request_id, "texts": inputs, "embeddings": answer.value,
                   "response_type": "embeddings_floats"})
        } else {
            json!({"id": ctx.request_id, "texts": inputs,
                   "embeddings": {"float": answer.value},
                   "response_type": "embeddings_by_type"})
        };
        Ok(mark(counted(out, tokens, 0), answer.stubbed))
    }

    pub(crate) async fn invoke(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        streaming: bool,
    ) -> Result<OpOutput, CloudError> {
        if input
            .header("accept")
            .filter(|_| !streaming)
            .is_some_and(|a| !a.contains("json") && !a.contains("*/*"))
        {
            return Err(invalid("MCLE answers InvokeModel in JSON only"));
        }
        let (_, model) = model_of(input, &ctx.scope)?;
        let body = parse(&input.raw)?;
        if model.is_embedding() {
            let (id, model) = model_of(input, &ctx.scope)?;
            if streaming {
                return Err(invalid("The model does not support streaming."));
            }
            return self.embedding(ctx, id, model, &body).await;
        }
        let (id, model) = chat_model(input, &ctx.scope)?;
        let request = chat_request(id, model, &body)?;
        let answer_id = response_id(&request);
        let input_tokens = request.input_tokens();
        let (events, stubbed) = self.chat(ctx, request).await?;
        if !streaming {
            let r = AiEngine::collect(events).map_err(coded)?;
            let out = response(model.family, model.id, &answer_id, &r)?;
            return Ok(mark(counted(out, r.usage.input, r.usage.output), stubbed));
        }
        let (list, failure) = chunks(model.family, model.id, &answer_id, input_tokens, events);
        let mut bytes = Vec::new();
        for chunk in list {
            eventstream::event(
                &mut bytes,
                "chunk",
                &json!({"bytes": B64.encode(chunk.to_string())}),
            );
        }
        if let Some(e) = failure {
            exception(&mut bytes, e);
        }
        Ok(mark(
            stream(bytes).with_header("x-amzn-bedrock-content-type", "application/json"),
            stubbed,
        ))
    }
}
