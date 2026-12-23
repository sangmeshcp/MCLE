//! `Converse` and `ConverseStream` shapes. Nova's `InvokeModel` body shares them.

use crate::{exception, invalid, object};
use mcle_cloud_aws::eventstream;
use mcle_engine_aigateway::{
    ChatEvent, ChatRequest, ChatResponse, Part, Role, StopReason, ToolChoice, ToolDef, Turn, Usage,
};
use mcle_sdk::CloudError;
use serde_json::{json, Value};

fn list<'a>(v: Option<&'a Value>, what: &str) -> Result<&'a [Value], CloudError> {
    match v {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(a)) => Ok(a),
        Some(_) => Err(invalid(format!("{what} must be a list"))),
    }
}

fn string<'a>(v: &'a Value, what: &str) -> Result<&'a str, CloudError> {
    v.as_str()
        .ok_or_else(|| invalid(format!("{what} must be a string")))
}

pub(crate) fn tool_name(name: &str) -> Result<String, CloudError> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if ok {
        Ok(name.to_string())
    } else {
        Err(invalid(
            "a tool name takes 1 to 64 letters, digits, `_` and `-`",
        ))
    }
}

fn result_content(v: &Value) -> Result<Value, CloudError> {
    let mut out = Vec::new();
    for block in list(Some(v), "toolResult.content")? {
        let block = object(block, "a tool result block", &["text", "json"])?;
        match (block.get("text"), block.get("json")) {
            (Some(t), None) => out.push(t.clone()),
            (None, Some(j)) => out.push(j.clone()),
            _ => return Err(invalid("a tool result block holds text or json")),
        }
    }
    Ok(Value::Array(out))
}

fn part(block: &Value) -> Result<Part, CloudError> {
    let block = object(block, "a content block", &["text", "toolUse", "toolResult"])?;
    if block.len() != 1 {
        return Err(invalid("a content block holds exactly one member"));
    }
    if let Some(t) = block.get("text") {
        return Ok(Part::Text(string(t, "text")?.to_string()));
    }
    if let Some(u) = block.get("toolUse") {
        let u = object(u, "toolUse", &["toolUseId", "name", "input"])?;
        return Ok(Part::ToolCall {
            id: string(u.get("toolUseId").unwrap_or(&Value::Null), "toolUseId")?.to_string(),
            name: tool_name(string(
                u.get("name").unwrap_or(&Value::Null),
                "toolUse.name",
            )?)?,
            arguments: u.get("input").cloned().unwrap_or_else(|| json!({})),
        });
    }
    let r = object(
        block.get("toolResult").unwrap_or(&Value::Null),
        "toolResult",
        &["toolUseId", "content", "status"],
    )?;
    Ok(Part::ToolResult {
        id: string(r.get("toolUseId").unwrap_or(&Value::Null), "toolUseId")?.to_string(),
        content: result_content(r.get("content").unwrap_or(&Value::Null))?,
        is_error: r.get("status").and_then(Value::as_str) == Some("error"),
    })
}

fn tools(config: &Value, request: &mut ChatRequest) -> Result<(), CloudError> {
    let config = object(config, "toolConfig", &["tools", "toolChoice"])?;
    for tool in list(config.get("tools"), "toolConfig.tools")? {
        let tool = object(tool, "a tool", &["toolSpec"])?;
        let spec = object(
            tool.get("toolSpec").unwrap_or(&Value::Null),
            "toolSpec",
            &["name", "description", "inputSchema"],
        )?;
        let schema = object(
            spec.get("inputSchema").unwrap_or(&Value::Null),
            "inputSchema",
            &["json"],
        )?;
        request.tools.push(ToolDef {
            name: tool_name(string(
                spec.get("name").unwrap_or(&Value::Null),
                "toolSpec.name",
            )?)?,
            description: spec
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            schema: schema.get("json").cloned().unwrap_or_else(|| json!({})),
        });
    }
    if request.tools.is_empty() {
        return Err(invalid("toolConfig.tools must not be empty"));
    }
    if let Some(choice) = config.get("toolChoice") {
        let choice = object(choice, "toolChoice", &["auto", "any", "tool"])?;
        request.tool_choice = match (choice.len(), choice.keys().next().map(String::as_str)) {
            (1, Some("auto")) => ToolChoice::Auto,
            (1, Some("any")) => ToolChoice::Any,
            (1, Some("tool")) => ToolChoice::Named(
                string(&choice["tool"]["name"], "toolChoice.tool.name")?.to_string(),
            ),
            _ => {
                return Err(invalid(
                    "toolChoice holds exactly one of auto, any and tool",
                ))
            }
        };
    }
    Ok(())
}

/// `inferenceConfig`, whose `topP` and `topK` do not change a stub and reach no backend.
pub(crate) fn inference(
    config: Option<&Value>,
    request: &mut ChatRequest,
) -> Result<(), CloudError> {
    let Some(config) = config else {
        return Ok(());
    };
    let c = object(
        config,
        "inferenceConfig",
        &["maxTokens", "temperature", "topP", "topK", "stopSequences"],
    )?;
    if let Some(n) = c.get("maxTokens") {
        request.max_tokens = Some(tokens(n)?);
    }
    request.temperature = number(c.get("temperature"), "temperature", 1.0)?;
    number(c.get("topP"), "topP", 1.0)?;
    for s in list(c.get("stopSequences"), "stopSequences")? {
        request.stop.push(string(s, "a stop sequence")?.to_string());
    }
    Ok(())
}

pub(crate) fn tokens(v: &Value) -> Result<u32, CloudError> {
    v.as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| invalid("the maximum number of tokens is out of range"))
}

pub(crate) fn number(v: Option<&Value>, what: &str, max: f64) -> Result<Option<f32>, CloudError> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_f64()
            .filter(|n| (0.0..=max).contains(n))
            .map(|n| Some(n as f32))
            .ok_or_else(|| invalid(format!("{what} must be between 0 and {max}"))),
    }
}

/// The request in a `Converse` body.
pub(crate) fn request(model: &str, body: &Value) -> Result<ChatRequest, CloudError> {
    let body = object(
        body,
        "the request",
        &[
            "messages",
            "system",
            "inferenceConfig",
            "toolConfig",
            // Only logged by AWS.
            "requestMetadata",
            "outputConfig",
        ],
    )?;
    let mut request = ChatRequest {
        model: model.to_string(),
        ..ChatRequest::default()
    };
    let mut system = Vec::new();
    for block in list(body.get("system"), "system")? {
        let block = object(block, "a system block", &["text"])?;
        system.push(Part::Text(
            string(block.get("text").unwrap_or(&Value::Null), "system.text")?.to_string(),
        ));
    }
    if !system.is_empty() {
        request.turns.push(Turn {
            role: Role::System,
            parts: system,
        });
    }
    for message in list(body.get("messages"), "messages")? {
        let m = object(message, "a message", &["role", "content"])?;
        let role = match m.get("role").and_then(Value::as_str) {
            Some("user") => Role::User,
            Some("assistant") => Role::Assistant,
            _ => return Err(invalid("a message's role is user or assistant")),
        };
        let parts = list(m.get("content"), "content")?
            .iter()
            .map(part)
            .collect::<Result<Vec<_>, _>>()?;
        if parts.is_empty() {
            return Err(invalid("a message has no content"));
        }
        request.turns.push(Turn { role, parts });
    }
    inference(body.get("inferenceConfig"), &mut request)?;
    if let Some(config) = body.get("toolConfig") {
        tools(config, &mut request)?;
    }
    if let Some(output) = body.get("outputConfig") {
        let output = object(output, "outputConfig", &["textFormat"])?;
        if let Some(format) = output.get("textFormat") {
            if format["type"] != "json_schema" {
                return Err(invalid("outputConfig.textFormat.type must be json_schema"));
            }
            let schema = string(
                &format["structure"]["jsonSchema"]["schema"],
                "jsonSchema.schema",
            )?;
            request.response_schema = Some(
                serde_json::from_str(schema)
                    .map_err(|e| invalid(format!("jsonSchema.schema is not JSON: {e}")))?,
            );
        }
    }
    Ok(request)
}

pub(crate) fn stop_reason(r: StopReason) -> &'static str {
    match r {
        StopReason::End => "end_turn",
        StopReason::MaxTokens => "max_tokens",
        StopReason::StopSequence => "stop_sequence",
        StopReason::ToolUse => "tool_use",
        StopReason::ContentFilter => "content_filtered",
    }
}

fn usage(u: Usage) -> Value {
    json!({
        "inputTokens": u.input,
        "outputTokens": u.output,
        "totalTokens": u.input.saturating_add(u.output),
    })
}

pub(crate) fn response(r: &ChatResponse) -> Value {
    let content: Vec<Value> = r
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::Text(t) => Some(json!({"text": t})),
            Part::ToolCall {
                id,
                name,
                arguments,
            } => Some(json!({"toolUse": {"toolUseId": id, "name": name, "input": arguments}})),
            Part::ToolResult { .. } => None,
        })
        .collect();
    json!({
        "output": {"message": {"role": "assistant", "content": content}},
        "stopReason": stop_reason(r.stop),
        "usage": usage(r.usage),
        "metrics": {"latencyMs": 0},
    })
}

/// The events of a stream as `(event type, payload)`, then the failure that ended it, if any.
pub(crate) fn events(events: Vec<ChatEvent>) -> (Vec<(&'static str, Value)>, Option<CloudError>) {
    let mut out = Vec::new();
    let mut index = 0;
    // The open block: a tool call's ID, or `None` for text.
    let mut open: Option<Option<String>> = None;
    for event in events {
        match event {
            ChatEvent::Start => out.push(("messageStart", json!({"role": "assistant"}))),
            ChatEvent::Text(text) => {
                if open.as_ref().is_some_and(Option::is_some) {
                    out.push(("contentBlockStop", json!({"contentBlockIndex": index})));
                    index += 1;
                }
                open = Some(None);
                out.push((
                    "contentBlockDelta",
                    json!({"contentBlockIndex": index, "delta": {"text": text}}),
                ));
            }
            ChatEvent::ToolCall {
                id,
                name,
                arguments,
            } => {
                if open.as_ref() != Some(&Some(id.clone())) {
                    if open.is_some() {
                        out.push(("contentBlockStop", json!({"contentBlockIndex": index})));
                        index += 1;
                    }
                    out.push((
                        "contentBlockStart",
                        json!({"contentBlockIndex": index,
                               "start": {"toolUse": {"toolUseId": id, "name": name}}}),
                    ));
                    open = Some(Some(id));
                }
                out.push((
                    "contentBlockDelta",
                    json!({"contentBlockIndex": index,
                           "delta": {"toolUse": {"input": arguments}}}),
                ));
            }
            ChatEvent::Stop { reason, usage: u } => {
                if open.take().is_some() {
                    out.push(("contentBlockStop", json!({"contentBlockIndex": index})));
                }
                out.push(("messageStop", json!({"stopReason": stop_reason(reason)})));
                out.push((
                    "metadata",
                    json!({"usage": usage(u), "metrics": {"latencyMs": 0}}),
                ));
            }
            ChatEvent::Error(e) => return (out, Some(e)),
        }
    }
    (out, None)
}

pub(crate) fn stream(chat: Vec<ChatEvent>) -> Vec<u8> {
    let (list, failure) = events(chat);
    let mut out = Vec::new();
    for (kind, payload) in list {
        eventstream::event(&mut out, kind, &payload);
    }
    if let Some(e) = failure {
        exception(&mut out, e);
    }
    out
}
