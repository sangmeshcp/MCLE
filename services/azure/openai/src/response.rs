use crate::{body, coded, invalid, mark, request, OpenAi};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mcle_engine_aigateway::{
    estimate_tokens, response_id, AiEngine, ChatEvent, ChatResponse, Part, StopReason, Usage,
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

fn usage(u: Usage) -> Value {
    json!({
        "prompt_tokens": u.input,
        "completion_tokens": u.output,
        "total_tokens": u.input.saturating_add(u.output),
    })
}

struct Envelope {
    id: String,
    created: i64,
    model: String,
}

impl Envelope {
    fn wrap(&self, object: &str, choices: Value) -> Value {
        json!({
            "id": self.id,
            "object": object,
            "created": self.created,
            "model": self.model,
            "choices": choices,
        })
    }
}

fn completion(e: &Envelope, r: &ChatResponse) -> Value {
    let text = r.text();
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
    let mut message = json!({"role": "assistant", "content": text, "refusal": null});
    if !calls.is_empty() {
        if text.is_empty() {
            message["content"] = Value::Null;
        }
        message["tool_calls"] = json!(calls);
    }
    let mut out = e.wrap(
        "chat.completion",
        json!([{"index": 0, "message": message, "finish_reason": finish(r.stop),
                "logprobs": null}]),
    );
    out["usage"] = usage(r.usage);
    out
}

/// Server-sent events, one `chat.completion.chunk` each.
fn sse(e: &Envelope, events: Vec<ChatEvent>, include_usage: bool) -> String {
    let mut out = String::new();
    let mut send = |v: Value| {
        out.push_str("data: ");
        out.push_str(&v.to_string());
        out.push_str("\n\n");
    };
    let chunk = |delta: Value, reason: Option<&str>| {
        e.wrap(
            "chat.completion.chunk",
            json!([{"index": 0, "delta": delta, "finish_reason": reason}]),
        )
    };
    let mut calls: Vec<String> = Vec::new();
    let mut failed = false;
    for event in events {
        match event {
            ChatEvent::Start => send(chunk(json!({"role": "assistant", "content": ""}), None)),
            ChatEvent::Text(t) => send(chunk(json!({"content": t}), None)),
            ChatEvent::ToolCall {
                id,
                name,
                arguments,
            } => {
                if calls.last() != Some(&id) {
                    calls.push(id.clone());
                    send(chunk(
                        json!({"tool_calls": [{"index": calls.len() - 1, "id": id,
                               "type": "function",
                               "function": {"name": name, "arguments": ""}}]}),
                        None,
                    ));
                }
                send(chunk(
                    json!({"tool_calls": [{"index": calls.len() - 1,
                           "function": {"arguments": arguments}}]}),
                    None,
                ));
            }
            ChatEvent::Stop { reason, usage: u } => {
                send(chunk(json!({}), Some(finish(reason))));
                if include_usage {
                    let mut last = e.wrap("chat.completion.chunk", json!([]));
                    last["usage"] = usage(u);
                    send(last);
                }
            }
            ChatEvent::Error(err) => {
                let err = coded(err);
                send(json!({"error": {"code": err.code, "message": err.message}}));
                failed = true;
            }
        }
    }
    if !failed {
        out.push_str("data: [DONE]\n\n");
    }
    out
}

impl OpenAi {
    pub(crate) async fn chat(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        model: &str,
    ) -> Result<OpOutput, CloudError> {
        let chat = request::chat(input, model)?;
        let envelope = Envelope {
            id: format!("chatcmpl-{}", response_id(&chat.request)),
            created: self.host.clock.now().unix_timestamp(),
            model: model.to_string(),
        };
        let answer = self
            .ai
            .chat(&ctx.sandbox, chat.request)
            .await
            .map_err(coded)?;
        let out = if chat.stream {
            OpOutput {
                status: 200,
                headers: Vec::new(),
                body: Body::Text {
                    content_type: "text/event-stream".into(),
                    data: sse(&envelope, answer.value, chat.include_usage),
                },
            }
        } else {
            let response = AiEngine::collect(answer.value).map_err(coded)?;
            OpOutput::json(completion(&envelope, &response))
        };
        Ok(mark(out, answer.stubbed))
    }

    pub(crate) async fn embeddings(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        model: &str,
    ) -> Result<OpOutput, CloudError> {
        let o = body(
            input,
            &["input", "model", "user", "dimensions", "encoding_format"],
        )?;
        let inputs: Vec<String> = match o.get("input") {
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(a)) => a
                .iter()
                .map(|v| v.as_str().map(str::to_string))
                .collect::<Option<_>>()
                .ok_or_else(|| invalid("MCLE takes strings as input, not token arrays"))?,
            _ => return Err(invalid("input is required")),
        };
        let size = if model.contains("3-large") {
            3072
        } else {
            1536
        };
        let dims = match o.get("dimensions").filter(|v| !v.is_null()) {
            None => size,
            Some(_) if model.contains("ada") => {
                return Err(invalid("this model does not take dimensions"))
            }
            Some(v) => v
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| (1..=size).contains(n))
                .ok_or_else(|| invalid(format!("dimensions must be between 1 and {size}")))?,
        };
        let base64 = match o.get("encoding_format").and_then(Value::as_str) {
            None | Some("float") => false,
            Some("base64") => true,
            Some(_) => return Err(invalid("encoding_format is float or base64")),
        };
        let answer = self
            .ai
            .embed(&ctx.sandbox, model, &inputs, dims)
            .await
            .map_err(coded)?;
        let data: Vec<Value> = answer
            .value
            .iter()
            .enumerate()
            .map(|(index, v)| {
                let embedding = if base64 {
                    let bytes: Vec<u8> = v.iter().flat_map(|n| n.to_le_bytes()).collect();
                    json!(B64.encode(bytes))
                } else {
                    json!(v)
                };
                json!({"object": "embedding", "index": index, "embedding": embedding})
            })
            .collect();
        let tokens: u32 = inputs.iter().map(|i| estimate_tokens(i)).sum();
        Ok(mark(
            OpOutput::json(json!({
                "object": "list",
                "data": data,
                "model": model,
                "usage": {"prompt_tokens": tokens, "total_tokens": tokens},
            })),
            answer.stubbed,
        ))
    }
}
