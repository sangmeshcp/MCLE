//! Replies that depend on the request alone. No model is involved.

use crate::{
    estimate_tokens, hex, schema, AiError, Backend, ChatEvent, ChatRequest, StopReason, ToolChoice,
    Usage,
};
use mcle_sdk::SandboxId;
use sha2::{Digest, Sha256};

/// Pieces a streamed reply is cut into, at most.
const CHUNKS: usize = 32;

pub struct StubBackend;

/// Cuts `s` into pieces on character boundaries.
pub(crate) fn chunks(s: &str) -> Vec<String> {
    let size = 8.max(s.len().div_ceil(CHUNKS));
    let mut out = Vec::new();
    let mut piece = String::new();
    for c in s.chars() {
        piece.push(c);
        if piece.len() >= size {
            out.push(std::mem::take(&mut piece));
        }
    }
    if !piece.is_empty() {
        out.push(piece);
    }
    out
}

/// Applies the stop sequences and the token limit.
pub(crate) fn cut(r: &ChatRequest, mut text: String) -> (String, StopReason) {
    let mut reason = StopReason::End;
    if let Some(at) = r.stop.iter().filter_map(|s| text.find(s.as_str())).min() {
        text.truncate(at);
        reason = StopReason::StopSequence;
    }
    if let Some(max) = r.max_tokens {
        let mut end = (max as usize).saturating_mul(4);
        if text.len() > end {
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            reason = StopReason::MaxTokens;
        }
    }
    (text, reason)
}

pub(crate) fn text_events(r: &ChatRequest, text: String) -> Vec<ChatEvent> {
    let (text, reason) = cut(r, text);
    let usage = Usage {
        input: r.input_tokens(),
        output: estimate_tokens(&text),
    };
    let mut out = vec![ChatEvent::Start];
    out.extend(chunks(&text).into_iter().map(ChatEvent::Text));
    out.push(ChatEvent::Stop { reason, usage });
    out
}

pub(crate) fn tool_events(r: &ChatRequest, name: &str, arguments: &str) -> Vec<ChatEvent> {
    let id = format!("call_{}", &r.fingerprint()[..24]);
    let usage = Usage {
        input: r.input_tokens(),
        output: estimate_tokens(arguments).saturating_add(estimate_tokens(name)),
    };
    let mut out = vec![ChatEvent::Start];
    out.extend(chunks(arguments).into_iter().map(|a| ChatEvent::ToolCall {
        id: id.clone(),
        name: name.to_string(),
        arguments: a,
    }));
    out.push(ChatEvent::Stop {
        reason: StopReason::ToolUse,
        usage,
    });
    out
}

#[async_trait::async_trait]
impl Backend for StubBackend {
    fn is_stub(&self) -> bool {
        true
    }

    async fn chat(&self, _sb: &SandboxId, r: &ChatRequest) -> Result<Vec<ChatEvent>, AiError> {
        let forced = match &r.tool_choice {
            ToolChoice::Named(n) => r.tools.iter().find(|t| &t.name == n),
            ToolChoice::Any => r.tools.first(),
            ToolChoice::Auto | ToolChoice::None => None,
        };
        if let Some(tool) = forced {
            let arguments = schema::minimal(&tool.schema).to_string();
            return Ok(tool_events(r, &tool.name, &arguments));
        }
        let text = match &r.response_schema {
            Some(s) => schema::minimal(s).to_string(),
            None => format!("stub:{}", &r.fingerprint()[..16]),
        };
        Ok(text_events(r, text))
    }

    async fn embed(
        &self,
        _sb: &SandboxId,
        model: &str,
        input: &[String],
        dims: usize,
    ) -> Result<Vec<Vec<f32>>, AiError> {
        Ok(input.iter().map(|i| vector(model, i, dims)).collect())
    }
}

/// A unit vector drawn from the hash of the model and input.
fn vector(model: &str, input: &str, dims: usize) -> Vec<f32> {
    let seed = Sha256::new()
        .chain_update(model.as_bytes())
        .chain_update([0])
        .chain_update(input.as_bytes())
        .finalize();
    let mut values = Vec::with_capacity(dims);
    let mut block = 0u32;
    while values.len() < dims {
        let bytes = Sha256::new()
            .chain_update(seed)
            .chain_update(block.to_be_bytes())
            .finalize();
        for c in bytes.as_chunks::<4>().0 {
            if values.len() < dims {
                let n = u32::from_be_bytes(*c);
                values.push((f64::from(n) / f64::from(u32::MAX) * 2.0 - 1.0) as f32);
            }
        }
        block += 1;
    }
    let norm = values
        .iter()
        .map(|v| f64::from(*v) * f64::from(*v))
        .sum::<f64>()
        .sqrt();
    if norm == 0.0 {
        values[0] = 1.0;
        return values;
    }
    values
        .into_iter()
        .map(|v| (f64::from(v) / norm) as f32)
        .collect()
}

/// An identifier for a response to `r`.
pub fn response_id(r: &ChatRequest) -> String {
    hex(&Sha256::digest(r.fingerprint().as_bytes()))[..32].to_string()
}
