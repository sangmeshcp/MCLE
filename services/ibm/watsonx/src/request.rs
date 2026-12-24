//! Chat and text generation requests.

use crate::{invalid, object};
use mcle_engine_aigateway::{ChatRequest, Part, Role, ToolChoice, ToolDef, Turn};
use mcle_sdk::CloudError;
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

fn number(v: &Value, what: &str, low: f64, high: f64) -> Result<Option<f64>, CloudError> {
    match v {
        Value::Null => Ok(None),
        v => v
            .as_f64()
            .filter(|n| (low..=high).contains(n))
            .map(Some)
            .ok_or_else(|| invalid(format!("{what} must be between {low} and {high}."))),
    }
}

fn tokens(v: &Value, what: &str) -> Result<Option<u32>, CloudError> {
    match v {
        Value::Null => Ok(None),
        v => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| invalid(format!("{what} is out of range."))),
    }
}

fn stops(v: &Value, r: &mut ChatRequest) -> Result<(), CloudError> {
    for s in list(v, "stop sequences")? {
        r.stop.push(text(s, "a stop sequence")?);
    }
    Ok(())
}

/// Message content: a string or a list of text parts.
fn content(v: &Value) -> Result<Vec<Part>, CloudError> {
    match v {
        Value::Null => Ok(Vec::new()),
        Value::String(s) => Ok(vec![Part::Text(s.clone())]),
        other => list(other, "content")?
            .iter()
            .map(|p| {
                object(p, "content", &["type", "text"])?;
                if p["type"] != "text" {
                    return Err(invalid("MCLE only supports text content."));
                }
                Ok(Part::Text(text(&p["text"], "text")?))
            })
            .collect(),
    }
}

fn message(m: &Value) -> Result<Turn, CloudError> {
    object(
        m,
        "a message",
        &["role", "content", "name", "tool_calls", "tool_call_id"],
    )?;
    let mut parts = content(&m["content"])?;
    let role = match m["role"].as_str() {
        Some("system") => Role::System,
        Some("user") => Role::User,
        Some("assistant") => {
            for call in list(&m["tool_calls"], "tool_calls")? {
                let arguments = text(&call["function"]["arguments"], "arguments")?;
                parts.push(Part::ToolCall {
                    id: text(&call["id"], "tool_calls.id")?,
                    name: text(&call["function"]["name"], "function.name")?,
                    arguments: serde_json::from_str(&arguments).unwrap_or(json!(arguments)),
                });
            }
            Role::Assistant
        }
        Some("tool") => {
            let said: String = parts
                .drain(..)
                .filter_map(|p| match p {
                    Part::Text(t) => Some(t),
                    _ => None,
                })
                .collect();
            parts.push(Part::ToolResult {
                id: text(&m["tool_call_id"], "tool_call_id")?,
                content: Value::String(said),
                is_error: false,
            });
            Role::Tool
        }
        _ => {
            return Err(invalid(
                "a message's role is system, user, assistant or tool.",
            ))
        }
    };
    if parts.is_empty() {
        return Err(invalid("a message has no content."));
    }
    Ok(Turn { role, parts })
}

pub(crate) const CHAT: &[&str] = &[
    "messages",
    "tools",
    "tool_choice",
    "tool_choice_option",
    "max_tokens",
    "max_completion_tokens",
    "temperature",
    "top_p",
    "n",
    "stop",
    "seed",
    "time_limit",
    "response_format",
];

pub(crate) fn chat(b: &Value, model: &str) -> Result<ChatRequest, CloudError> {
    let mut r = ChatRequest {
        model: model.to_string(),
        ..ChatRequest::default()
    };
    for m in list(&b["messages"], "messages")? {
        r.turns.push(message(m)?);
    }
    r.temperature = number(&b["temperature"], "temperature", 0.0, 2.0)?.map(|t| t as f32);
    number(&b["top_p"], "top_p", 0.0, 1.0)?;
    if !(b["n"].is_null() || b["n"] == 1) {
        return Err(invalid("MCLE answers with one choice: n must be 1."));
    }
    r.max_tokens = tokens(&b["max_completion_tokens"], "max_completion_tokens")?
        .or(tokens(&b["max_tokens"], "max_tokens")?);
    stops(&b["stop"], &mut r)?;
    for t in list(&b["tools"], "tools")? {
        if t["type"] != "function" {
            return Err(invalid("MCLE only supports function tools."));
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
    r.tool_choice = match (b["tool_choice_option"].as_str(), &b["tool_choice"]) {
        (None | Some("auto"), Value::Null) => ToolChoice::Auto,
        (Some("none"), Value::Null) => ToolChoice::None,
        (Some("required"), Value::Null) => ToolChoice::Any,
        (None, c) => ToolChoice::Named(text(&c["function"]["name"], "tool_choice.function.name")?),
        _ => return Err(invalid("unsupported tool choice.")),
    };
    r.response_schema = match b["response_format"]["type"].as_str() {
        None if b["response_format"].is_null() => None,
        Some("text") => None,
        Some("json_object") => Some(json!({"type": "object"})),
        Some("json_schema") => Some(b["response_format"]["json_schema"]["schema"].clone()),
        _ => return Err(invalid("unsupported response_format.")),
    };
    Ok(r)
}

/// Text generation takes one prompt and, by default, stops after 20 tokens.
pub(crate) fn generation(b: &Value, model: &str) -> Result<ChatRequest, CloudError> {
    let mut r = ChatRequest {
        model: model.to_string(),
        turns: vec![Turn {
            role: Role::User,
            parts: vec![Part::Text(text(&b["input"], "input")?)],
        }],
        max_tokens: Some(20),
        ..ChatRequest::default()
    };
    let p = &b["parameters"];
    if p.is_null() {
        return Ok(r);
    }
    object(
        p,
        "parameters",
        &[
            "decoding_method",
            "max_new_tokens",
            "min_new_tokens",
            "stop_sequences",
            "temperature",
            "top_p",
            "top_k",
            "random_seed",
            "repetition_penalty",
            "time_limit",
        ],
    )?;
    if let Some(n) = tokens(&p["max_new_tokens"], "max_new_tokens")? {
        r.max_tokens = Some(n);
    }
    tokens(&p["min_new_tokens"], "min_new_tokens")?;
    r.temperature = number(&p["temperature"], "temperature", 0.0, 2.0)?.map(|t| t as f32);
    number(&p["top_p"], "top_p", 0.0, 1.0)?;
    number(&p["top_k"], "top_k", 1.0, 100.0)?;
    number(&p["repetition_penalty"], "repetition_penalty", 1.0, 2.0)?;
    stops(&p["stop_sequences"], &mut r)?;
    Ok(r)
}
