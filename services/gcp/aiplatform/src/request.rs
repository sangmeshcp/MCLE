//! `generateContent` requests.

use crate::{invalid, only};
use mcle_engine_aigateway::{ChatRequest, Part, Role, ToolChoice, ToolDef, Turn};
use mcle_sdk::CloudError;
use serde_json::{json, Map, Value};

fn object<'a>(v: &'a Value, what: &str) -> Result<&'a Map<String, Value>, CloudError> {
    v.as_object()
        .ok_or_else(|| invalid(format!("{what} must be an object.")))
}

fn list<'a>(v: &'a Value, what: &str) -> Result<&'a [Value], CloudError> {
    match v {
        Value::Null => Ok(&[]),
        Value::Array(a) => Ok(a),
        _ => Err(invalid(format!("{what} must be a list."))),
    }
}

fn text(v: &Value, what: &str) -> Result<String, CloudError> {
    v.as_str()
        .map(str::to_string)
        .ok_or_else(|| invalid(format!("{what} must be a string.")))
}

/// A `Schema` spells types in capitals; JSON Schema does not. The body was parsed by
/// `serde_json`, whose recursion limit bounds the depth.
fn json_schema(v: &Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| {
                    let v = match v.as_str() {
                        Some(s) if k == "type" => json!(s.to_ascii_lowercase()),
                        _ => json_schema(v),
                    };
                    (k.clone(), v)
                })
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(json_schema).collect()),
        other => other.clone(),
    }
}

/// The API reads proto JSON, which takes a member by either spelling, and some clients send
/// `function_calling_config`. Members that hold the caller's own data keep their keys. The depth
/// is bounded as in `json_schema`.
pub(crate) fn camel(v: &Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| {
                    let mut words = k.split('_');
                    let mut name = words.next().unwrap_or_default().to_string();
                    for w in words {
                        let mut c = w.chars();
                        name.extend(c.next().map(|f| f.to_ascii_uppercase()));
                        name.push_str(c.as_str());
                    }
                    let own = matches!(
                        name.as_str(),
                        "args"
                            | "response"
                            | "parameters"
                            | "parametersJsonSchema"
                            | "responseSchema"
                            | "responseJsonSchema"
                    );
                    let v = if own { v.clone() } else { camel(v) };
                    (name, v)
                })
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(camel).collect()),
        other => other.clone(),
    }
}

fn parts(content: &Value, calls: &mut Vec<(String, String)>) -> Result<Vec<Part>, CloudError> {
    only(object(content, "content")?, &["role", "parts"])?;
    let mut out = Vec::new();
    for p in list(&content["parts"], "parts")? {
        let o = object(p, "a part")?;
        only(o, &["text", "functionCall", "functionResponse"])?;
        if let Some(t) = o.get("text") {
            out.push(Part::Text(text(t, "text")?));
        } else if let Some(c) = o.get("functionCall") {
            let name = text(&c["name"], "functionCall.name")?;
            let id = c["id"]
                .as_str()
                .map_or_else(|| format!("call-{}-{name}", calls.len()), str::to_string);
            calls.push((id.clone(), name.clone()));
            out.push(Part::ToolCall {
                id,
                name,
                arguments: match &c["args"] {
                    Value::Null => json!({}),
                    a => a.clone(),
                },
            });
        } else if let Some(r) = o.get("functionResponse") {
            // Without an ID, a response answers the call of the same name.
            let name = text(&r["name"], "functionResponse.name")?;
            let id = r["id"]
                .as_str()
                .map(str::to_string)
                .or_else(|| {
                    calls
                        .iter()
                        .rev()
                        .find(|c| c.1 == name)
                        .map(|c| c.0.clone())
                })
                .ok_or_else(|| invalid("a functionResponse answers no functionCall."))?;
            out.push(Part::ToolResult {
                id,
                content: r["response"].clone(),
                is_error: false,
            });
        } else {
            return Err(invalid("a part is empty."));
        }
    }
    if out.is_empty() {
        return Err(invalid("a content has no parts."));
    }
    Ok(out)
}

fn number(v: &Value, what: &str, low: f64, high: f64) -> Result<f64, CloudError> {
    v.as_f64()
        .filter(|n| (low..=high).contains(n))
        .ok_or_else(|| invalid(format!("{what} must be between {low} and {high}.")))
}

fn config(v: &Value, r: &mut ChatRequest) -> Result<(), CloudError> {
    let o = object(v, "generationConfig")?;
    only(
        o,
        &[
            "temperature",
            "topP",
            "topK",
            "maxOutputTokens",
            "stopSequences",
            "candidateCount",
            "seed",
            "responseMimeType",
            "responseSchema",
            "responseJsonSchema",
        ],
    )?;
    let get = |k: &str| o.get(k).filter(|v| !v.is_null());
    if let Some(t) = get("temperature") {
        r.temperature = Some(number(t, "temperature", 0.0, 2.0)? as f32);
    }
    if let Some(p) = get("topP") {
        number(p, "topP", 0.0, 1.0)?;
    }
    if let Some(k) = get("topK") {
        number(k, "topK", 1.0, 1000.0)?;
    }
    if get("candidateCount").is_some_and(|n| n != 1) {
        return Err(invalid("MCLE answers with one candidate."));
    }
    if let Some(n) = get("maxOutputTokens") {
        r.max_tokens = Some(
            n.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| invalid("maxOutputTokens is out of range."))?,
        );
    }
    if let Some(s) = get("stopSequences") {
        let s = list(s, "stopSequences")?;
        if s.len() > 5 {
            return Err(invalid("at most 5 stopSequences."));
        }
        for s in s {
            r.stop.push(text(s, "stopSequences")?);
        }
    }
    let schema = get("responseJsonSchema")
        .cloned()
        .or_else(|| get("responseSchema").map(json_schema));
    match get("responseMimeType").and_then(Value::as_str) {
        None | Some("text/plain") if schema.is_none() => {}
        Some("application/json") => {
            r.response_schema = Some(schema.unwrap_or_else(|| json!({"type": "object"})));
        }
        _ => {
            return Err(invalid(
                "a schema needs responseMimeType application/json; MCLE has no other types.",
            ))
        }
    }
    Ok(())
}

fn tools(v: &Value, r: &mut ChatRequest) -> Result<(), CloudError> {
    for tool in list(v, "tools")? {
        only(object(tool, "a tool")?, &["functionDeclarations"])?;
        for f in list(&tool["functionDeclarations"], "functionDeclarations")? {
            only(
                object(f, "a function")?,
                &["name", "description", "parameters", "parametersJsonSchema"],
            )?;
            let schema = match (&f["parametersJsonSchema"], &f["parameters"]) {
                (Value::Null, Value::Null) => json!({"type": "object"}),
                (Value::Null, s) => json_schema(s),
                (s, _) => s.clone(),
            };
            r.tools.push(ToolDef {
                name: text(&f["name"], "name")?,
                description: f["description"].as_str().unwrap_or_default().to_string(),
                schema,
            });
        }
    }
    Ok(())
}

fn tool_choice(v: &Value) -> Result<ToolChoice, CloudError> {
    only(object(v, "toolConfig")?, &["functionCallingConfig"])?;
    let c = &v["functionCallingConfig"];
    only(
        object(c, "functionCallingConfig")?,
        &["mode", "allowedFunctionNames"],
    )?;
    let names = list(&c["allowedFunctionNames"], "allowedFunctionNames")?;
    Ok(match c["mode"].as_str() {
        None | Some("AUTO" | "MODE_UNSPECIFIED") if names.is_empty() => ToolChoice::Auto,
        Some("NONE") if names.is_empty() => ToolChoice::None,
        Some("ANY") => match names {
            [] => ToolChoice::Any,
            [one] => ToolChoice::Named(text(one, "allowedFunctionNames")?),
            _ => return Err(invalid("MCLE takes one name in allowedFunctionNames.")),
        },
        _ => return Err(invalid("unsupported functionCallingConfig.")),
    })
}

/// The members of a request body that make up the prompt.
pub(crate) fn chat(body: &Map<String, Value>, model: &str) -> Result<ChatRequest, CloudError> {
    let get = |k: &str| body.get(k).filter(|v| !v.is_null());
    let mut r = ChatRequest {
        model: model.to_string(),
        ..ChatRequest::default()
    };
    let mut calls = Vec::new();
    if let Some(s) = get("systemInstruction") {
        r.turns.push(Turn {
            role: Role::System,
            parts: parts(s, &mut calls)?,
        });
    }
    let contents = list(
        get("contents").ok_or_else(|| invalid("contents is required."))?,
        "contents",
    )?;
    for c in contents {
        let role = match c["role"].as_str() {
            None | Some("user" | "function") => Role::User,
            Some("model") => Role::Assistant,
            Some(_) => return Err(invalid("a content's role is user or model.")),
        };
        r.turns.push(Turn {
            role,
            parts: parts(c, &mut calls)?,
        });
    }
    if let Some(c) = get("generationConfig") {
        config(c, &mut r)?;
    }
    if let Some(t) = get("tools") {
        tools(t, &mut r)?;
    }
    if let Some(c) = get("toolConfig") {
        r.tool_choice = tool_choice(c)?;
    }
    Ok(r)
}
