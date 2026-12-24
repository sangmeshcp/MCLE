use crate::{body, invalid, only, request, Vertex};
use mcle_engine_aigateway::{
    estimate_tokens, response_id, AiEngine, ChatEvent, Part, StopReason, Usage,
};
use mcle_sdk::{Body, CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

const PROMPT: &[&str] = &[
    "contents",
    "systemInstruction",
    "generationConfig",
    "tools",
    "toolConfig",
];

fn finish(r: StopReason) -> &'static str {
    match r {
        StopReason::End | StopReason::StopSequence | StopReason::ToolUse => "STOP",
        StopReason::MaxTokens => "MAX_TOKENS",
        StopReason::ContentFilter => "SAFETY",
    }
}

fn usage(u: Usage) -> Value {
    json!({
        "promptTokenCount": u.input,
        "candidatesTokenCount": u.output,
        "totalTokenCount": u.input.saturating_add(u.output),
    })
}

fn candidate(parts: Vec<Value>, reason: Option<StopReason>) -> Value {
    let mut c = json!({"content": {"role": "model", "parts": parts}, "index": 0});
    if let Some(r) = reason {
        c["finishReason"] = json!(finish(r));
    }
    c
}

fn part(p: &Part) -> Option<Value> {
    match p {
        Part::Text(t) => Some(json!({"text": t})),
        Part::ToolCall {
            id,
            name,
            arguments,
        } => Some(json!({"functionCall": {"id": id, "name": name, "args": arguments}})),
        Part::ToolResult { .. } => None,
    }
}

/// The `GenerateContentResponse` messages of a stream: text as it comes, then each call whole,
/// with the finish reason and usage on the last.
fn chunks(events: Vec<ChatEvent>, envelope: &Value) -> Result<Vec<Value>, CloudError> {
    let wrap = |parts: Vec<Value>, reason: Option<StopReason>| {
        let mut out = envelope.clone();
        out["candidates"] = json!([candidate(parts, reason)]);
        out
    };
    let mut out = Vec::new();
    let mut calls: Vec<(String, String, String)> = Vec::new();
    for event in events {
        match event {
            ChatEvent::Start => {}
            ChatEvent::Text(t) => out.push(wrap(vec![json!({"text": t})], None)),
            ChatEvent::ToolCall {
                id,
                name,
                arguments,
            } => match calls.last_mut().filter(|c| c.0 == id) {
                Some(c) => c.2.push_str(&arguments),
                None => calls.push((id, name, arguments)),
            },
            ChatEvent::Stop { reason, usage: u } => {
                let parts = calls
                    .drain(..)
                    .map(|(id, name, args)| {
                        let args: Value = serde_json::from_str(&args).unwrap_or_default();
                        json!({"functionCall": {"id": id, "name": name, "args": args}})
                    })
                    .collect();
                let mut last = wrap(parts, Some(reason));
                last["usageMetadata"] = usage(u);
                out.push(last);
            }
            ChatEvent::Error(e) => {
                if out.is_empty() {
                    return Err(e);
                }
                out.push(
                    json!({"error": {"code": e.http_status, "message": e.message,
                                          "status": e.code}}),
                );
            }
        }
    }
    Ok(out)
}

fn mark(out: OpOutput, stubbed: bool) -> OpOutput {
    if stubbed {
        out.with_header("x-mcle-stub", "true")
    } else {
        out
    }
}

impl Vertex {
    pub(crate) async fn generate(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        model: &str,
        stream: bool,
    ) -> Result<OpOutput, CloudError> {
        let r = request::chat(&body(input, PROMPT)?, model)?;
        let envelope = json!({"modelVersion": model, "responseId": response_id(&r)});
        let answer = self.ai.chat(&ctx.sandbox, r).await?;
        let out = if !stream {
            let response = AiEngine::collect(answer.value)?;
            let mut out = envelope;
            let parts = response.parts.iter().filter_map(part).collect();
            out["candidates"] = json!([candidate(parts, Some(response.stop))]);
            out["usageMetadata"] = usage(response.usage);
            OpOutput::json(out)
        } else if input.query("alt") == Some("sse") {
            let data = chunks(answer.value, &envelope)?
                .iter()
                .map(|c| format!("data: {c}\n\n"))
                .collect();
            OpOutput {
                status: 200,
                headers: Vec::new(),
                body: Body::Text {
                    content_type: "text/event-stream".into(),
                    data,
                },
            }
        } else {
            OpOutput::json(Value::Array(chunks(answer.value, &envelope)?))
        };
        Ok(mark(out, answer.stubbed))
    }

    pub(crate) async fn predict(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        model: &str,
        size: usize,
    ) -> Result<OpOutput, CloudError> {
        let o = body(input, &["instances", "parameters"])?;
        let instances = o
            .get("instances")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("instances is required."))?;
        let mut texts = Vec::new();
        for i in instances {
            let i = i
                .as_object()
                .ok_or_else(|| invalid("an instance must be an object."))?;
            only(i, &["content", "task_type", "taskType", "title"])?;
            let content = i.get("content").and_then(Value::as_str);
            texts.push(
                content
                    .ok_or_else(|| invalid("an instance needs content."))?
                    .to_string(),
            );
        }
        let mut dims = size;
        if let Some(p) = o.get("parameters").filter(|p| !p.is_null()) {
            let p = p
                .as_object()
                .ok_or_else(|| invalid("parameters must be an object."))?;
            only(p, &["outputDimensionality", "autoTruncate"])?;
            if let Some(d) = p.get("outputDimensionality").filter(|d| !d.is_null()) {
                dims = d
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .filter(|n| (1..=size).contains(n))
                    .ok_or_else(|| {
                        invalid(format!(
                            "outputDimensionality must be between 1 and {size}."
                        ))
                    })?;
            }
        }
        let answer = self.ai.embed(&ctx.sandbox, model, &texts, dims).await?;
        let predictions: Vec<Value> = answer
            .value
            .iter()
            .zip(&texts)
            .map(|(v, t)| {
                json!({"embeddings": {"values": v,
                       "statistics": {"truncated": false, "token_count": estimate_tokens(t)}}})
            })
            .collect();
        let characters: usize = texts.iter().map(|t| t.chars().count()).sum();
        Ok(mark(
            OpOutput::json(json!({
                "predictions": predictions,
                "metadata": {"billableCharacterCount": characters},
            })),
            answer.stubbed,
        ))
    }
}

pub(crate) fn count_tokens(input: &OpInput, model: &str) -> Result<OpOutput, CloudError> {
    let known: Vec<&str> = PROMPT
        .iter()
        .copied()
        .chain(["model", "instances"])
        .collect();
    let o = body(input, &known)?;
    let r = request::chat(&o, model)?;
    r.check()?;
    Ok(OpOutput::json(json!({"totalTokens": r.input_tokens()})))
}
