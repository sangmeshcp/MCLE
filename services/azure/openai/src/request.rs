//! Chat completion requests.

use crate::{body, invalid};
use mcle_engine_aigateway::{ChatRequest, Part, Role, ToolChoice, ToolDef, Turn};
use mcle_sdk::{CloudError, OpInput};
use serde_json::{json, Value};

pub(crate) struct Chat {
    pub request: ChatRequest,
    pub stream: bool,
    pub include_usage: bool,
}

const KNOWN: &[&str] = &[
    "messages",
    "model",
    "temperature",
    "top_p",
    "n",
    "stream",
    "stream_options",
    "stop",
    "max_tokens",
    "max_completion_tokens",
    "presence_penalty",
    "frequency_penalty",
    "logit_bias",
    "logprobs",
    "seed",
    "user",
    "tools",
    "tool_choice",
    "parallel_tool_calls",
    "response_format",
    "store",
];

fn text(v: &Value, what: &str) -> Result<String, CloudError> {
    v.as_str()
        .map(str::to_string)
        .ok_or_else(|| invalid(format!("{what} must be a string")))
}

/// Message content: a string or a list of text parts.
fn content(v: &Value) -> Result<Vec<Part>, CloudError> {
    match v {
        Value::Null => Ok(Vec::new()),
        Value::String(s) => Ok(vec![Part::Text(s.clone())]),
        Value::Array(a) => a
            .iter()
            .map(|p| {
                if p["type"] != "text" {
                    return Err(invalid("MCLE only supports text content"));
                }
                Ok(Part::Text(text(&p["text"], "text")?))
            })
            .collect(),
        _ => Err(invalid("content must be a string or a list")),
    }
}

fn message(m: &Value) -> Result<Turn, CloudError> {
    let o = m
        .as_object()
        .ok_or_else(|| invalid("a message must be an object"))?;
    if let Some((k, _)) = o.iter().find(|(k, v)| {
        !matches!(
            k.as_str(),
            "role" | "content" | "name" | "tool_calls" | "tool_call_id" | "refusal"
        ) && !v.is_null()
    }) {
        return Err(invalid(format!("MCLE does not support `{k}` in a message")));
    }
    let (role, parts) = match m["role"].as_str() {
        Some("system" | "developer") => (Role::System, content(&m["content"])?),
        Some("user") => (Role::User, content(&m["content"])?),
        Some("assistant") => {
            let mut parts = content(&m["content"])?;
            for call in m["tool_calls"].as_array().into_iter().flatten() {
                let arguments = text(&call["function"]["arguments"], "arguments")?;
                parts.push(Part::ToolCall {
                    id: text(&call["id"], "tool_calls.id")?,
                    name: text(&call["function"]["name"], "function.name")?,
                    // Models may return arguments that are not JSON; they go back as sent.
                    arguments: serde_json::from_str(&arguments).unwrap_or(json!(arguments)),
                });
            }
            (Role::Assistant, parts)
        }
        Some("tool") => {
            let said = content(&m["content"])?
                .into_iter()
                .filter_map(|p| match p {
                    Part::Text(t) => Some(t),
                    _ => None,
                })
                .collect::<String>();
            (
                Role::Tool,
                vec![Part::ToolResult {
                    id: text(&m["tool_call_id"], "tool_call_id")?,
                    content: Value::String(said),
                    is_error: false,
                }],
            )
        }
        _ => {
            return Err(invalid(
                "a message's role is system, developer, user, assistant or tool",
            ))
        }
    };
    if parts.is_empty() {
        return Err(invalid("a message has no content"));
    }
    Ok(Turn { role, parts })
}

fn within(v: Option<&Value>, what: &str, low: f64, high: f64) -> Result<Option<f64>, CloudError> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_f64()
            .filter(|n| (low..=high).contains(n))
            .map(Some)
            .ok_or_else(|| invalid(format!("{what} must be between {low} and {high}"))),
    }
}

pub(crate) fn chat(input: &OpInput, model: &str) -> Result<Chat, CloudError> {
    let o = body(input, KNOWN)?;
    let get = |k: &str| o.get(k).filter(|v| !v.is_null());
    let flag = |k: &str| match get(k) {
        None => Ok(false),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| invalid(format!("{k} must be a boolean"))),
    };
    let mut r = ChatRequest {
        model: model.to_string(),
        ..ChatRequest::default()
    };
    for m in get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("messages is required"))?
    {
        r.turns.push(message(m)?);
    }
    r.temperature = within(get("temperature"), "temperature", 0.0, 2.0)?.map(|t| t as f32);
    within(get("top_p"), "top_p", 0.0, 1.0)?;
    for k in ["presence_penalty", "frequency_penalty"] {
        if within(get(k), k, -2.0, 2.0)?.is_some_and(|n| n != 0.0) {
            return Err(invalid(format!("MCLE does not support {k}")));
        }
    }
    if get("n").is_some_and(|n| n != 1) {
        return Err(invalid("MCLE answers with one choice: n must be 1"));
    }
    if get("logit_bias").is_some_and(|v| *v != json!({})) {
        return Err(invalid("MCLE does not support logit_bias"));
    }
    if flag("logprobs")? {
        return Err(invalid("MCLE does not support logprobs"));
    }
    if flag("store")? {
        return Err(invalid("MCLE does not store completions"));
    }
    flag("parallel_tool_calls")?;
    if let Some(n) = get("max_completion_tokens").or_else(|| get("max_tokens")) {
        r.max_tokens = Some(
            n.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| invalid("max_tokens is out of range"))?,
        );
    }
    match get("stop") {
        None => {}
        Some(Value::String(s)) => r.stop.push(s.clone()),
        Some(Value::Array(a)) if a.len() <= 4 => {
            for s in a {
                r.stop.push(text(s, "stop")?);
            }
        }
        Some(_) => return Err(invalid("stop is a string or up to 4 strings")),
    }
    for t in get("tools").and_then(Value::as_array).into_iter().flatten() {
        if t["type"] != "function" {
            return Err(invalid("MCLE only supports function tools"));
        }
        let f = &t["function"];
        r.tools.push(ToolDef {
            name: text(&f["name"], "function.name")?,
            description: f["description"].as_str().unwrap_or_default().to_string(),
            schema: match &f["parameters"] {
                Value::Null => json!({"type": "object"}),
                p => p.clone(),
            },
        });
    }
    r.tool_choice = match get("tool_choice") {
        None => ToolChoice::Auto,
        Some(Value::String(s)) => match s.as_str() {
            "auto" => ToolChoice::Auto,
            "none" => ToolChoice::None,
            "required" => ToolChoice::Any,
            _ => return Err(invalid("tool_choice is auto, none, required or a function")),
        },
        Some(c) => ToolChoice::Named(text(&c["function"]["name"], "tool_choice.function.name")?),
    };
    if let Some(format) = get("response_format") {
        r.response_schema = match format["type"].as_str() {
            Some("text") => None,
            Some("json_object") => Some(json!({"type": "object"})),
            Some("json_schema") => Some(format["json_schema"]["schema"].clone()),
            _ => {
                return Err(invalid(
                    "response_format.type is text, json_object or json_schema",
                ))
            }
        };
    }
    let stream = flag("stream")?;
    let include_usage = match get("stream_options") {
        None => false,
        Some(_) if !stream => return Err(invalid("stream_options needs stream")),
        Some(v) => v["include_usage"] == true,
    };
    Ok(Chat {
        request: r,
        stream,
        include_usage,
    })
}
