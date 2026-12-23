use crate::AiError;
use mcle_sdk::CloudError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;
const MAX_TURNS: usize = 1000;
const MAX_PARTS: usize = 4000;
const MAX_TOOLS: usize = 128;
const MAX_STOPS: usize = 128;
/// Nesting of tool arguments, tool results and schemas.
pub const MAX_DEPTH: usize = 64;
pub const MAX_TOKENS: u32 = 1_000_000;
const MAX_INPUTS: usize = 2048;
pub const MAX_DIMS: usize = 3072;
/// Numbers in one embedding reply, which keeps it under 4 MiB.
const MAX_VALUES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    Text(String),
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
    },
    ToolResult {
        id: String,
        content: Value,
        is_error: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Turn {
    pub role: Role,
    pub parts: Vec<Part>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolChoice {
    #[default]
    Auto,
    None,
    Any,
    Named(String),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ChatRequest {
    pub model: String,
    pub turns: Vec<Turn>,
    pub tools: Vec<ToolDef>,
    pub tool_choice: ToolChoice,
    pub max_tokens: Option<u32>,
    pub stop: Vec<String>,
    pub temperature: Option<f32>,
    pub response_schema: Option<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    End,
    MaxTokens,
    StopSequence,
    ToolUse,
    /// Only a scripted rule produces this.
    ContentFilter,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input: u32,
    pub output: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ChatEvent {
    Start,
    Text(String),
    /// `arguments` is a piece of the JSON text; pieces of one call share its `id`.
    ToolCall {
        id: String,
        name: String,
        arguments: String,
    },
    Stop {
        reason: StopReason,
        usage: Usage,
    },
    Error(CloudError),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChatResponse {
    pub parts: Vec<Part>,
    pub stop: StopReason,
    pub usage: Usage,
}

impl ChatResponse {
    pub fn text(&self) -> String {
        self.parts
            .iter()
            .filter_map(|p| match p {
                Part::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }
}

/// Whether nothing in `v` is nested deeper than `max`. Iterative.
pub fn within_depth(v: &Value, max: usize) -> bool {
    let mut stack = vec![(v, 1usize)];
    while let Some((v, depth)) = stack.pop() {
        if depth > max {
            return false;
        }
        match v {
            Value::Array(a) => stack.extend(a.iter().map(|x| (x, depth + 1))),
            Value::Object(o) => stack.extend(o.values().map(|x| (x, depth + 1))),
            _ => {}
        }
    }
    true
}

impl ChatRequest {
    /// The limits every facade shares.
    pub fn check(&self) -> Result<(), AiError> {
        let bad = |m: &str| Err(CloudError::invalid(m.to_string()));
        if self.model.is_empty() || self.model.len() > 2048 {
            return bad("the model ID is missing or too long");
        }
        if self.turns.iter().all(|t| t.role == Role::System) {
            return bad("the request has no messages");
        }
        if self.turns.len() > MAX_TURNS
            || self.turns.iter().map(|t| t.parts.len()).sum::<usize>() > MAX_PARTS
        {
            return bad("the request has too many messages");
        }
        if self.tools.len() > MAX_TOOLS {
            return bad("the request has too many tools");
        }
        if self.stop.len() > MAX_STOPS || self.stop.iter().any(|s| s.is_empty() || s.len() > 512) {
            return bad("the stop sequences are empty, too long or too many");
        }
        if self.max_tokens.is_some_and(|n| n == 0 || n > MAX_TOKENS) {
            return bad("the maximum number of tokens is out of range");
        }
        let values = self
            .tools
            .iter()
            .map(|t| &t.schema)
            .chain(self.response_schema.iter())
            .chain(self.turns.iter().flat_map(|t| {
                t.parts.iter().filter_map(|p| match p {
                    Part::ToolCall { arguments, .. } => Some(arguments),
                    Part::ToolResult { content, .. } => Some(content),
                    Part::Text(_) => None,
                })
            }));
        for v in values {
            if !within_depth(v, MAX_DEPTH) {
                return bad("a document in the request is nested too deeply");
            }
        }
        match &self.tool_choice {
            ToolChoice::Named(n) if !self.tools.iter().any(|t| &t.name == n) => {
                bad("the chosen tool is not one of the request's tools")
            }
            ToolChoice::Any if self.tools.is_empty() => bad("a tool is required but none is given"),
            _ => Ok(()),
        }
    }

    pub fn last_user_text(&self) -> String {
        let Some(turn) = self
            .turns
            .iter()
            .rev()
            .find(|t| matches!(t.role, Role::User | Role::Tool))
        else {
            return String::new();
        };
        turn.parts
            .iter()
            .map(|p| match p {
                Part::Text(text) => text.clone(),
                Part::ToolResult { content, .. } => content.to_string(),
                Part::ToolCall { .. } => String::new(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Hex SHA-256 of the canonical request: the same request has the same value in every run.
    pub fn fingerprint(&self) -> String {
        let v = serde_json::to_value(self).unwrap_or_default();
        let mut canonical = String::new();
        write_canonical(&v, &mut canonical, 0);
        hex(&Sha256::digest(canonical.as_bytes()))
    }

    pub fn input_tokens(&self) -> u32 {
        let mut n = 0u32;
        for part in self.turns.iter().flat_map(|t| &t.parts) {
            n = n.saturating_add(match part {
                Part::Text(text) => estimate_tokens(text),
                Part::ToolCall {
                    name, arguments, ..
                } => estimate_tokens(name).saturating_add(estimate_tokens(&arguments.to_string())),
                Part::ToolResult { content, .. } => estimate_tokens(&content.to_string()),
            });
        }
        for t in &self.tools {
            n = n
                .saturating_add(estimate_tokens(&t.description))
                .saturating_add(estimate_tokens(&t.schema.to_string()));
        }
        n
    }
}

// Object keys are sorted whatever map serde_json was built with. `check` bounds the depth of
// every document a request holds, so this recursion is bounded too.
fn write_canonical(v: &Value, out: &mut String, depth: usize) {
    if depth > MAX_DEPTH + 8 {
        return;
    }
    match v {
        Value::Array(a) => {
            out.push('[');
            for x in a {
                write_canonical(x, out, depth + 1);
                out.push(',');
            }
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            for k in keys {
                out.push_str(&Value::String(k.clone()).to_string());
                out.push(':');
                write_canonical(&o[k], out, depth + 1);
                out.push(',');
            }
            out.push('}');
        }
        other => out.push_str(&other.to_string()),
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// An approximation: the larger of the word count and a quarter of the length.
pub fn estimate_tokens(text: &str) -> u32 {
    let words = text.split_whitespace().count();
    u32::try_from(words.max(text.len().div_ceil(4))).unwrap_or(u32::MAX)
}

pub(crate) fn check_embed(input: &[String], dims: usize) -> Result<(), AiError> {
    let bad = |m: String| Err(CloudError::invalid(m));
    if input.is_empty() || input.len() > MAX_INPUTS {
        return bad(format!("between 1 and {MAX_INPUTS} inputs are needed"));
    }
    if input.iter().any(String::is_empty) {
        return bad("an input is empty".into());
    }
    if input.iter().map(String::len).sum::<usize>() > MAX_REQUEST_BYTES {
        return bad("the inputs are too long".into());
    }
    if dims == 0 || dims > MAX_DIMS {
        return bad(format!("dimensions must be between 1 and {MAX_DIMS}"));
    }
    if input.len().saturating_mul(dims) > MAX_VALUES {
        return bad(
            "the reply would be too large: send fewer inputs or ask for fewer dimensions".into(),
        );
    }
    Ok(())
}
