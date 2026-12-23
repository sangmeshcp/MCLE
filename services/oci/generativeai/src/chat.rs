use crate::{invalid, mark, model, object, GenerativeAi};
use mcle_engine_aigateway::{
    AiEngine, ChatEvent, ChatRequest, ChatResponse, Part, Role, StopReason, ToolChoice, ToolDef,
    Turn, Usage,
};
use mcle_sdk::{Body, CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

fn text(v: &Value, what: &str) -> Result<String, CloudError> {
    v.as_str()
        .map(str::to_string)
        .ok_or_else(|| invalid(format!("{what} must be a string.")))
}

fn list<'a>(v: &'a Value, what: &str) -> Result<&'a [Value], CloudError> {
    match v {
        Value::Null => Ok(&[]),
        Value::Array(a) => Ok(a),
        _ => Err(invalid(format!("{what} must be a list."))),
    }
}

/// The members both formats share.
const COMMON: &[&str] = &[
    "apiFormat",
    "isStream",
    "maxTokens",
    "temperature",
    "topP",
    "topK",
];

fn common(c: &Value, r: &mut ChatRequest) -> Result<(), CloudError> {
    let range = |k: &str, high: f64| match &c[k] {
        Value::Null => Ok(None),
        v => v
            .as_f64()
            .filter(|n| (0.0..=high).contains(n))
            .map(Some)
            .ok_or_else(|| invalid(format!("{k} must be between 0 and {high}."))),
    };
    r.temperature = range("temperature", 2.0)?.map(|t| t as f32);
    range("topP", 1.0)?;
    range("topK", 500.0)?;
    if !c["maxTokens"].is_null() {
        r.max_tokens = Some(
            c["maxTokens"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| invalid("maxTokens is out of range."))?,
        );
    }
    Ok(())
}

fn stops(v: &Value, r: &mut ChatRequest) -> Result<(), CloudError> {
    for s in list(v, "stop sequences")? {
        r.stop.push(text(s, "a stop sequence")?);
    }
    Ok(())
}

fn content(v: &Value) -> Result<Vec<Part>, CloudError> {
    list(v, "content")?
        .iter()
        .map(|p| {
            object(p, "content", &["type", "text"])?;
            if p["type"] != "TEXT" {
                return Err(invalid("MCLE only supports TEXT content."));
            }
            Ok(Part::Text(text(&p["text"], "text")?))
        })
        .collect()
}

fn generic(c: &Value, r: &mut ChatRequest) -> Result<(), CloudError> {
    let extra = ["messages", "stop", "numGenerations", "tools", "toolChoice"];
    let known: Vec<&str> = COMMON.iter().chain(&extra).copied().collect();
    object(c, "chatRequest", &known)?;
    if !(c["numGenerations"].is_null() || c["numGenerations"] == 1) {
        return Err(invalid("MCLE answers with one choice."));
    }
    stops(&c["stop"], r)?;
    for m in list(&c["messages"], "messages")? {
        object(
            m,
            "a message",
            &["role", "content", "name", "toolCalls", "toolCallId"],
        )?;
        let mut parts = content(&m["content"])?;
        let role = match m["role"].as_str() {
            Some("SYSTEM" | "DEVELOPER") => Role::System,
            Some("USER") => Role::User,
            Some("ASSISTANT") => {
                for call in list(&m["toolCalls"], "toolCalls")? {
                    let arguments = text(&call["arguments"], "arguments")?;
                    parts.push(Part::ToolCall {
                        id: text(&call["id"], "toolCalls.id")?,
                        name: text(&call["name"], "toolCalls.name")?,
                        arguments: serde_json::from_str(&arguments).unwrap_or(json!(arguments)),
                    });
                }
                Role::Assistant
            }
            Some("TOOL") => {
                let said: String = parts
                    .drain(..)
                    .filter_map(|p| match p {
                        Part::Text(t) => Some(t),
                        _ => None,
                    })
                    .collect();
                parts.push(Part::ToolResult {
                    id: text(&m["toolCallId"], "toolCallId")?,
                    content: Value::String(said),
                    is_error: false,
                });
                Role::Tool
            }
            _ => {
                return Err(invalid(
                    "a message's role is SYSTEM, USER, ASSISTANT or TOOL.",
                ))
            }
        };
        if parts.is_empty() {
            return Err(invalid("a message has no content."));
        }
        r.turns.push(Turn { role, parts });
    }
    for t in list(&c["tools"], "tools")? {
        object(t, "a tool", &["type", "name", "description", "parameters"])?;
        if t["type"] != "FUNCTION" {
            return Err(invalid("MCLE only supports FUNCTION tools."));
        }
        r.tools.push(ToolDef {
            name: text(&t["name"], "name")?,
            description: t["description"].as_str().unwrap_or_default().to_string(),
            schema: match &t["parameters"] {
                Value::Null => json!({"type": "object"}),
                p => p.clone(),
            },
        });
    }
    r.tool_choice = match c["toolChoice"]["type"].as_str() {
        None if c["toolChoice"].is_null() => ToolChoice::Auto,
        Some("AUTO") => ToolChoice::Auto,
        Some("NONE") => ToolChoice::None,
        Some("REQUIRED") => ToolChoice::Any,
        Some("FUNCTION") => ToolChoice::Named(text(&c["toolChoice"]["name"], "toolChoice.name")?),
        _ => {
            return Err(invalid(
                "toolChoice.type is AUTO, NONE, REQUIRED or FUNCTION.",
            ))
        }
    };
    Ok(())
}

fn cohere(c: &Value, r: &mut ChatRequest) -> Result<(), CloudError> {
    let extra = [
        "message",
        "chatHistory",
        "preambleOverride",
        "stopSequences",
    ];
    let known: Vec<&str> = COMMON.iter().chain(&extra).copied().collect();
    object(c, "chatRequest", &known)?;
    stops(&c["stopSequences"], r)?;
    let say = |role, t: String| Turn {
        role,
        parts: vec![Part::Text(t)],
    };
    if let Some(p) = c["preambleOverride"].as_str() {
        r.turns.push(say(Role::System, p.to_string()));
    }
    for m in list(&c["chatHistory"], "chatHistory")? {
        object(m, "a chatHistory entry", &["role", "message"])?;
        let role = match m["role"].as_str() {
            Some("SYSTEM") => Role::System,
            Some("USER") => Role::User,
            Some("CHATBOT") => Role::Assistant,
            _ => return Err(invalid("a chatHistory role is SYSTEM, USER or CHATBOT.")),
        };
        r.turns.push(say(role, text(&m["message"], "message")?));
    }
    r.turns
        .push(say(Role::User, text(&c["message"], "message")?));
    Ok(())
}

fn usage(u: Usage) -> Value {
    json!({
        "promptTokens": u.input,
        "completionTokens": u.output,
        "totalTokens": u.input.saturating_add(u.output),
    })
}

fn said(t: &str) -> Value {
    json!([{"type": "TEXT", "text": t}])
}

fn generic_reason(r: StopReason) -> &'static str {
    match r {
        StopReason::End | StopReason::StopSequence => "stop",
        StopReason::MaxTokens => "length",
        StopReason::ToolUse => "tool_calls",
        StopReason::ContentFilter => "content_filter",
    }
}

fn cohere_reason(r: StopReason) -> &'static str {
    match r {
        StopReason::MaxTokens => "MAX_TOKENS",
        StopReason::ContentFilter => "ERROR_TOXIC",
        _ => "COMPLETE",
    }
}

fn answer(is_cohere: bool, r: &ChatResponse, now: &str) -> Value {
    if is_cohere {
        return json!({"apiFormat": "COHERE", "text": r.text(),
                      "finishReason": cohere_reason(r.stop), "usage": usage(r.usage)});
    }
    let calls: Vec<Value> = r
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::ToolCall {
                id,
                name,
                arguments,
            } => Some(json!({"type": "FUNCTION", "id": id, "name": name,
                             "arguments": arguments.to_string()})),
            _ => None,
        })
        .collect();
    let mut message = json!({"role": "ASSISTANT", "content": said(&r.text())});
    if !calls.is_empty() {
        message["toolCalls"] = json!(calls);
    }
    json!({"apiFormat": "GENERIC", "timeCreated": now,
           "choices": [{"index": 0, "message": message, "finishReason": generic_reason(r.stop)}],
           "usage": usage(r.usage)})
}

/// Server-sent events: text as it comes, each tool call whole, then the finish reason.
fn sse(is_cohere: bool, events: Vec<ChatEvent>) -> Result<String, CloudError> {
    let mut out = String::new();
    let mut send = |v: Value| {
        out.push_str("data: ");
        out.push_str(&v.to_string());
        out.push_str("\n\n");
    };
    let mut calls: Vec<(String, String, String)> = Vec::new();
    let mut sent = false;
    for event in events {
        match event {
            ChatEvent::Start => {}
            ChatEvent::Text(t) => {
                sent = true;
                send(if is_cohere {
                    json!({"apiFormat": "COHERE", "text": t})
                } else {
                    json!({"index": 0, "message": {"role": "ASSISTANT", "content": said(&t)}})
                });
            }
            ChatEvent::ToolCall {
                id,
                name,
                arguments,
            } => match calls.last_mut().filter(|c| c.0 == id) {
                Some(c) => c.2.push_str(&arguments),
                None => calls.push((id, name, arguments)),
            },
            ChatEvent::Stop { reason, .. } => {
                for (id, name, arguments) in calls.drain(..) {
                    send(
                        json!({"index": 0, "message": {"role": "ASSISTANT", "toolCalls": [
                        {"type": "FUNCTION", "id": id, "name": name, "arguments": arguments}]}}),
                    );
                }
                send(if is_cohere {
                    json!({"apiFormat": "COHERE", "finishReason": cohere_reason(reason)})
                } else {
                    json!({"index": 0, "finishReason": generic_reason(reason)})
                });
            }
            ChatEvent::Error(e) => {
                if !sent {
                    return Err(e);
                }
                send(json!({"code": e.code, "message": e.message}));
            }
        }
    }
    Ok(out)
}

impl GenerativeAi {
    pub(crate) async fn chat(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let model = model(input, &["chatRequest"])?;
        let c = &input.body["chatRequest"];
        let is_cohere = match c["apiFormat"].as_str() {
            Some("COHERE") => true,
            Some("GENERIC") => false,
            _ => return Err(invalid("MCLE supports the GENERIC and COHERE formats.")),
        };
        if !model.contains('.') || model.starts_with("cohere.embed-") {
            return Err(invalid(format!("`{model}` is not a chat model.")));
        }
        if is_cohere != model.starts_with("cohere.") {
            return Err(invalid(
                "Cohere models take the COHERE format; other models take GENERIC.",
            ));
        }
        let mut r = ChatRequest {
            model: model.to_string(),
            ..ChatRequest::default()
        };
        if is_cohere {
            cohere(c, &mut r)?;
        } else {
            generic(c, &mut r)?;
        }
        common(c, &mut r)?;
        let answered = self.ai.chat(&ctx.sandbox, r).await?;
        let out = if c["isStream"] == true {
            OpOutput {
                status: 200,
                headers: Vec::new(),
                body: Body::Text {
                    content_type: "text/event-stream".into(),
                    data: sse(is_cohere, answered.value)?,
                },
            }
        } else {
            let response = AiEngine::collect(answered.value)?;
            let now = mcle_cloud_oci::ts(self.host.clock.now());
            OpOutput::json(json!({
                "modelId": model,
                "modelVersion": "1.0",
                "chatResponse": answer(is_cohere, &response, &now),
            }))
        };
        Ok(mark(out, answered.stubbed))
    }
}
