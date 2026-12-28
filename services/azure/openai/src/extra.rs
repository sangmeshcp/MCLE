//! Text completions, and placeholder images and transcriptions.

use crate::{body, coded, invalid, mark, request, OpenAi};
use mcle_engine_aigateway::{estimate_tokens, response_id, AiEngine, StopReason};
use mcle_sdk::{Body, CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

/// A transparent 1x1 PNG, the picture every image request gets.
const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

fn text_output(content_type: &str, data: String) -> OpOutput {
    OpOutput {
        status: 200,
        headers: Vec::new(),
        body: Body::Text {
            content_type: content_type.into(),
            data,
        },
    }
}

/// Text fields of an upload, and the length of its file.
type Form = (Vec<(String, String)>, Option<usize>);

fn form(input: &OpInput) -> Result<Form, CloudError> {
    let bad = || invalid("the request must be multipart/form-data");
    let boundary = input
        .header("content-type")
        .filter(|c| c.starts_with("multipart/form-data"))
        .and_then(|c| c.split("boundary=").nth(1))
        .map(|b| {
            format!(
                "--{}",
                b.split(';').next().unwrap_or_default().trim_matches('"')
            )
        })
        .ok_or_else(bad)?;
    let raw: &[u8] = &input.raw;
    let find = |from: usize, needle: &[u8]| {
        raw.get(from..)?
            .windows(needle.len())
            .position(|w| w == needle)
            .map(|i| from + i)
    };
    let mut fields = Vec::new();
    let mut file = None;
    let mut at = find(0, boundary.as_bytes()).ok_or_else(bad)? + boundary.len();
    while !raw[at..].starts_with(b"--") {
        let head_end = find(at, b"\r\n\r\n").ok_or_else(bad)?;
        let head = String::from_utf8_lossy(&raw[at..head_end]).into_owned();
        let start = head_end + 4;
        let end = find(start, format!("\r\n{boundary}").as_bytes()).ok_or_else(bad)?;
        let name = head
            .split("; name=\"")
            .nth(1)
            .and_then(|n| n.split('"').next())
            .ok_or_else(bad)?;
        if name == "file" {
            file = Some(end - start);
        } else {
            let value = String::from_utf8_lossy(&raw[start..end]).into_owned();
            fields.push((name.to_string(), value));
        }
        at = end + 2 + boundary.len();
    }
    Ok((fields, file))
}

impl OpenAi {
    pub(crate) async fn completions(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        model: &str,
    ) -> Result<OpOutput, CloudError> {
        let o = body(
            input,
            &[
                "prompt",
                "model",
                "max_tokens",
                "temperature",
                "top_p",
                "stop",
                "stream",
                "n",
                "user",
                "presence_penalty",
                "frequency_penalty",
                "echo",
                "best_of",
                "logit_bias",
            ],
        )?;
        let prompt = match o.get("prompt") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Array(a)) if a.len() == 1 && a[0].is_string() => {
                a[0].as_str().unwrap_or_default().to_string()
            }
            _ => return Err(invalid("MCLE takes one prompt, as a string")),
        };
        if o.get("best_of").is_some_and(|v| !v.is_null() && *v != 1) {
            return Err(invalid("MCLE answers with one choice: best_of must be 1"));
        }
        // The rest means what it does for a chat of one user message.
        let mut chat = json!({"messages": [{"role": "user", "content": prompt}]});
        for (k, v) in &o {
            if !matches!(k.as_str(), "prompt" | "echo" | "best_of" | "model") {
                chat[k] = v.clone();
            }
        }
        let mut as_chat = input.clone();
        as_chat.raw = chat.to_string().into_bytes().into();
        let chat = request::chat(&as_chat, model)?;
        let id = format!("cmpl-{}", response_id(&chat.request));
        let created = self.host.clock.now().unix_timestamp();
        let answer = self
            .ai
            .chat(&ctx.sandbox, chat.request)
            .await
            .map_err(coded)?;
        let response = AiEngine::collect(answer.value).map_err(coded)?;
        let mut text = response.text();
        if o.get("echo") == Some(&json!(true)) {
            text = format!("{prompt}{text}");
        }
        let finish = match response.stop {
            StopReason::MaxTokens => "length",
            StopReason::ContentFilter => "content_filter",
            _ => "stop",
        };
        let mut reply = json!({
            "id": id, "object": "text_completion", "created": created, "model": model,
            "choices": [{"text": text, "index": 0, "finish_reason": finish, "logprobs": null}],
        });
        let usage = json!({
            "prompt_tokens": estimate_tokens(&prompt),
            "completion_tokens": response.usage.output,
            "total_tokens": estimate_tokens(&prompt).saturating_add(response.usage.output),
        });
        let out = if chat.stream {
            text_output(
                "text/event-stream",
                format!("data: {reply}\n\ndata: [DONE]\n\n"),
            )
        } else {
            reply["usage"] = usage;
            OpOutput::json(reply)
        };
        Ok(mark(out, answer.stubbed))
    }

    pub(crate) fn images(&self, input: &OpInput) -> Result<OpOutput, CloudError> {
        let o = body(
            input,
            &[
                "prompt",
                "model",
                "n",
                "size",
                "response_format",
                "quality",
                "style",
                "user",
            ],
        )?;
        let prompt = o
            .get("prompt")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())
            .ok_or_else(|| invalid("prompt is required"))?;
        let n = match o.get("n").filter(|v| !v.is_null()) {
            None => 1,
            Some(v) => v
                .as_u64()
                .filter(|n| (1..=10).contains(n))
                .ok_or_else(|| invalid("n is 1 to 10"))?,
        };
        let data = match o.get("response_format").and_then(Value::as_str) {
            None | Some("url") => {
                json!({"url": format!("data:image/png;base64,{PNG}"), "revised_prompt": prompt})
            }
            Some("b64_json") => json!({"b64_json": PNG, "revised_prompt": prompt}),
            Some(_) => return Err(invalid("response_format is url or b64_json")),
        };
        let reply = json!({
            "created": self.host.clock.now().unix_timestamp(),
            "data": vec![data; n as usize],
        });
        Ok(mark(OpOutput::json(reply), true))
    }

    pub(crate) fn transcription(
        &self,
        input: &OpInput,
        task: &str,
    ) -> Result<OpOutput, CloudError> {
        let (fields, file) = form(input)?;
        let bytes = file.ok_or_else(|| invalid("file is required"))?;
        let field = |name: &str| {
            fields
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        };
        if let Some((k, _)) = fields.iter().find(|(k, _)| {
            !matches!(
                k.as_str(),
                "model" | "response_format" | "language" | "prompt" | "temperature"
            )
        }) {
            return Err(invalid(format!(
                "MCLE does not support the `{k}` parameter"
            )));
        }
        let text = format!("stub: {task} of {bytes} bytes of audio");
        let out = match field("response_format").unwrap_or("json") {
            "json" => OpOutput::json(json!({"text": text})),
            "text" => text_output("text/plain; charset=utf-8", text),
            "verbose_json" => OpOutput::json(json!({
                "task": task, "language": field("language").unwrap_or("english"),
                "duration": 0.0, "text": text, "segments": [],
            })),
            _ => return Err(invalid("MCLE answers in json, text or verbose_json")),
        };
        Ok(mark(out, true))
    }
}
