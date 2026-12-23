use crate::{mark, model, not_supported, request, Watsonx, CHAT_MODELS};
use mcle_engine_aigateway::{
    response_id, AiEngine, ChatEvent, ChatResponse, Part, StopReason, Usage,
};
use mcle_sdk::{Body, CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

fn finish(r: StopReason) -> &'static str {
    match r {
        StopReason::End | StopReason::StopSequence => "stop",
        StopReason::MaxTokens => "length",
        StopReason::ToolUse => "tool_calls",
        StopReason::ContentFilter => "content_filter",
    }
}

fn stop_reason(r: StopReason) -> &'static str {
    match r {
        StopReason::MaxTokens => "max_tokens",
        StopReason::StopSequence => "stop_sequence",
        StopReason::ContentFilter => "error",
        _ => "eos_token",
    }
}

fn usage(u: Usage) -> Value {
    json!({
        "prompt_tokens": u.input,
        "completion_tokens": u.output,
        "total_tokens": u.input.saturating_add(u.output),
    })
}

fn completion(r: &ChatResponse) -> Value {
    let calls: Vec<Value> = r
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::ToolCall {
                id,
                name,
                arguments,
            } => Some(json!({"id": id, "type": "function",
                             "function": {"name": name, "arguments": arguments.to_string()}})),
            _ => None,
        })
        .collect();
    let mut message = json!({"role": "assistant", "content": r.text()});
    if !calls.is_empty() {
        message["tool_calls"] = json!(calls);
    }
    json!([{"index": 0, "message": message, "finish_reason": finish(r.stop)}])
}

fn event(out: &mut String, n: usize, data: &Value) {
    out.push_str(&format!("id: {n}\nevent: message\ndata: {data}\n\n"));
}

/// One SSE event for each piece of the reply. `envelope` holds what every chunk repeats.
fn sse(events: Vec<ChatEvent>, envelope: &Value, chat: bool) -> Result<String, CloudError> {
    let mut out = String::new();
    let mut n = 0;
    let mut calls: Vec<String> = Vec::new();
    for e in events {
        let mut chunk = envelope.clone();
        match e {
            ChatEvent::Start => continue,
            ChatEvent::Text(t) if chat => {
                chunk["choices"] = json!([{"index": 0, "delta": {"content": t},
                                           "finish_reason": null}]);
            }
            ChatEvent::Text(t) => {
                chunk["results"] = json!([{"generated_text": t, "stop_reason": "not_finished"}]);
            }
            ChatEvent::ToolCall {
                id,
                name,
                arguments,
            } => {
                if calls.last() != Some(&id) {
                    calls.push(id.clone());
                }
                chunk["choices"] = json!([{"index": 0, "delta": {"tool_calls": [
                    {"index": calls.len() - 1, "id": id, "type": "function",
                     "function": {"name": name, "arguments": arguments}}]},
                    "finish_reason": null}]);
            }
            ChatEvent::Stop { reason, usage: u } => {
                if chat {
                    chunk["choices"] =
                        json!([{"index": 0, "delta": {}, "finish_reason": finish(reason)}]);
                    chunk["usage"] = usage(u);
                } else {
                    chunk["results"] = json!([{"generated_text": "",
                        "generated_token_count": u.output, "input_token_count": u.input,
                        "stop_reason": stop_reason(reason)}]);
                }
            }
            ChatEvent::Error(e) => {
                if n == 0 {
                    return Err(e);
                }
                out.push_str(&format!(
                    "event: error\ndata: {}\n\n",
                    json!({"errors": [{"code": e.code, "message": e.message}]})
                ));
                break;
            }
        }
        n += 1;
        event(&mut out, n, &chunk);
    }
    Ok(out)
}

fn stream(data: String) -> OpOutput {
    OpOutput {
        status: 200,
        headers: Vec::new(),
        body: Body::Text {
            content_type: "text/event-stream".into(),
            data,
        },
    }
}

impl Watsonx {
    pub(crate) async fn chat(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        streamed: bool,
    ) -> Result<OpOutput, CloudError> {
        let model = model(input, request::CHAT)?;
        if !CHAT_MODELS.contains(&model) {
            return Err(not_supported(model));
        }
        let r = request::chat(&input.body, model)?;
        let now = self.host.clock.now();
        let mut envelope = json!({
            "id": format!("chat-{}", response_id(&r)),
            "model_id": model,
            "model": model,
            "created": now.unix_timestamp(),
            "created_at": mcle_cloud_ibm::ts(now),
        });
        let answer = self.ai.chat(&ctx.sandbox, r).await?;
        let out = if streamed {
            stream(sse(answer.value, &envelope, true)?)
        } else {
            let response = AiEngine::collect(answer.value)?;
            envelope["choices"] = completion(&response);
            envelope["usage"] = usage(response.usage);
            OpOutput::json(envelope)
        };
        Ok(mark(out, answer.stubbed))
    }

    pub(crate) async fn generate(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        streamed: bool,
    ) -> Result<OpOutput, CloudError> {
        let model = model(input, &["input", "parameters"])?;
        if !CHAT_MODELS.contains(&model) {
            return Err(not_supported(model));
        }
        let r = request::generation(&input.body, model)?;
        let mut envelope = json!({
            "model_id": model,
            "created_at": mcle_cloud_ibm::ts(self.host.clock.now()),
        });
        let answer = self.ai.chat(&ctx.sandbox, r).await?;
        let out = if streamed {
            stream(sse(answer.value, &envelope, false)?)
        } else {
            let r = AiEngine::collect(answer.value)?;
            envelope["results"] = json!([{"generated_text": r.text(),
                "generated_token_count": r.usage.output, "input_token_count": r.usage.input,
                "stop_reason": stop_reason(r.stop)}]);
            OpOutput::json(envelope)
        };
        Ok(mark(out, answer.stubbed))
    }
}
