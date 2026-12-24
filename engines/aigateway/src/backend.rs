//! A local server that speaks the OpenAI wire format, named by `MCLE_AI_URL`. Plain HTTP, no
//! proxy, no redirects, and nothing of the caller's request but the prompt goes to it.

use crate::{
    estimate_tokens, stub, within_depth, AiError, Backend, ChatEvent, ChatRequest, Part, Role,
    StopReason, ToolChoice, Usage, MAX_DEPTH,
};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, SandboxId};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

/// Marks a request as MCLE's, so that one that comes back is refused.
pub const HOP_HEADER: &str = "x-mcle-ai-hop";
const MAX_RESPONSE: usize = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(120);

/// The base URL of the server, split into what a connection and a request line need.
#[derive(Clone, Debug, PartialEq)]
pub struct BackendUrl {
    /// Without brackets.
    pub host: String,
    pub port: u16,
    pub path: String,
}

impl BackendUrl {
    pub fn parse(url: &str) -> Result<Self, String> {
        if url.starts_with("https://") {
            return Err("MCLE_AI_URL must be plain http: MCLE has no TLS client".into());
        }
        let rest = url
            .strip_prefix("http://")
            .ok_or("MCLE_AI_URL must start with http://")?;
        if rest.contains(['?', '#', '@']) || rest.bytes().any(|b| b <= b' ' || b >= 0x7f) {
            return Err("MCLE_AI_URL takes a host, a port and a path only".into());
        }
        let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let (host, port) = match authority.strip_prefix('[') {
            Some(v6) => {
                let (host, after) = v6.split_once(']').ok_or("MCLE_AI_URL has no closing ]")?;
                (host, after.strip_prefix(':'))
            }
            None => match authority.split_once(':') {
                Some((h, p)) => (h, Some(p)),
                None => (authority, None),
            },
        };
        if host.is_empty() {
            return Err("MCLE_AI_URL names no host".into());
        }
        let port = match port {
            None => 80,
            Some(p) => p.parse().map_err(|_| "MCLE_AI_URL has a bad port")?,
        };
        Ok(BackendUrl {
            host: host.to_string(),
            port,
            path: path.trim_end_matches('/').to_string(),
        })
    }

    /// Whether the name or address as written is loopback. The addresses it resolves to are
    /// checked again when connecting.
    pub fn is_loopback(&self) -> bool {
        self.host.eq_ignore_ascii_case("localhost")
            || self.host.parse::<IpAddr>().is_ok_and(loopback)
    }

    fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

fn loopback(ip: IpAddr) -> bool {
    ip.to_canonical().is_loopback()
}

/// What the `MCLE_AI_*` environment variables ask for.
#[derive(Clone, Debug, Default)]
pub struct Config {
    pub url: Option<BackendUrl>,
    /// Requested model ID to the server's name for it; `*` stands for every other ID.
    pub models: BTreeMap<String, String>,
    pub api_key: Option<String>,
    pub allow_remote: bool,
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        Self::from_vars(|k| std::env::var(k).ok())
    }

    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let get = |k: &str| var(k).filter(|v| !v.is_empty());
        let allow_remote = get("MCLE_AI_ALLOW_REMOTE").as_deref() == Some("1");
        let url = get("MCLE_AI_URL")
            .map(|u| BackendUrl::parse(&u))
            .transpose()?;
        if let Some(u) = url.as_ref().filter(|u| !u.is_loopback() && !allow_remote) {
            return Err(format!(
                "MCLE_AI_URL points at {}, which is not loopback; set MCLE_AI_ALLOW_REMOTE=1 to \
                 send prompts there",
                u.host
            ));
        }
        let mut models = BTreeMap::new();
        for pair in get("MCLE_AI_MODEL_MAP")
            .iter()
            .flat_map(|m| m.split(','))
            .filter(|p| !p.trim().is_empty())
        {
            let (from, to) = pair
                .split_once('=')
                .ok_or("MCLE_AI_MODEL_MAP takes requested=local pairs separated by commas")?;
            models.insert(from.trim().to_string(), to.trim().to_string());
        }
        let api_key = get("MCLE_AI_API_KEY");
        if api_key
            .as_ref()
            .is_some_and(|k| !k.bytes().all(|b| (0x20..0x7f).contains(&b)))
        {
            return Err("MCLE_AI_API_KEY holds characters a header cannot".into());
        }
        Ok(Config {
            url,
            models,
            api_key,
            allow_remote,
        })
    }
}

fn unavailable(why: impl std::fmt::Display) -> CloudError {
    CloudError::new(
        ErrorKind::Internal,
        format!("MCLE: the server at MCLE_AI_URL failed: {why}"),
    )
    .with_status(503)
}

pub struct OpenAiCompatible {
    url: BackendUrl,
    config: Config,
    timeout: Duration,
}

impl OpenAiCompatible {
    pub fn new(url: BackendUrl, config: Config) -> Self {
        OpenAiCompatible {
            url,
            config,
            timeout: TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn model<'a>(&'a self, requested: &'a str) -> &'a str {
        self.config
            .models
            .get(requested)
            .or_else(|| self.config.models.get("*"))
            .map_or(requested, String::as_str)
    }

    async fn addresses(&self) -> Result<Vec<SocketAddr>, AiError> {
        let found: Vec<SocketAddr> =
            tokio::net::lookup_host((self.url.host.as_str(), self.url.port))
                .await
                .map_err(unavailable)?
                .collect();
        if !self.config.allow_remote && !found.iter().all(|a| loopback(a.ip())) {
            return Err(unavailable(
                "its name resolves to an address that is not loopback",
            ));
        }
        Ok(found)
    }

    async fn send(&self, endpoint: &str, body: &Value) -> Result<Value, AiError> {
        let addresses = self.addresses().await?;
        let stream = tokio::net::TcpStream::connect(addresses.as_slice())
            .await
            .map_err(unavailable)?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(unavailable)?;
        let mut request = hyper::Request::post(format!("{}{endpoint}", self.url.path))
            .header("host", self.url.authority())
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .header("user-agent", "mcle")
            .header(HOP_HEADER, "1");
        if let Some(key) = &self.config.api_key {
            request = request.header("authorization", format!("Bearer {key}"));
        }
        let request = request
            .body(Full::new(Bytes::from(body.to_string())))
            .map_err(unavailable)?;
        let exchange = async move {
            let response = sender.send_request(request).await.map_err(unavailable)?;
            let status = response.status();
            let mut body = response.into_body();
            let mut data = Vec::new();
            while let Some(frame) = body.frame().await {
                if let Ok(chunk) = frame.map_err(unavailable)?.into_data() {
                    if data.len() + chunk.len() > MAX_RESPONSE {
                        return Err(unavailable("its answer is larger than 4 MiB"));
                    }
                    data.extend_from_slice(&chunk);
                }
            }
            if !status.is_success() {
                let said: String = String::from_utf8_lossy(&data).chars().take(200).collect();
                if status.as_u16() == 429 {
                    return Err(CloudError::throttled(format!(
                        "MCLE: the server at MCLE_AI_URL is throttling: {said}"
                    )));
                }
                return Err(unavailable(format!("it answered {status}: {said}")));
            }
            serde_json::from_slice(&data).map_err(|_| unavailable("its answer is not JSON"))
        };
        // The connection's future does the I/O, so it runs beside the exchange and ends with it.
        tokio::pin!(exchange);
        tokio::select! {
            out = &mut exchange => out,
            done = connection => match done {
                Ok(()) => exchange.await,
                Err(e) => Err(unavailable(e)),
            },
        }
    }

    async fn post(&self, endpoint: &str, body: &Value) -> Result<Value, AiError> {
        tokio::time::timeout(self.timeout, self.send(endpoint, body))
            .await
            .map_err(|_| unavailable("it did not answer in time"))?
    }
}

fn joined(parts: &[Part]) -> String {
    parts
        .iter()
        .filter_map(|p| match p {
            Part::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect()
}

fn messages(r: &ChatRequest) -> Vec<Value> {
    let mut out = Vec::new();
    for turn in &r.turns {
        // Tool results are messages of their own, ahead of what the user said with them.
        for p in &turn.parts {
            if let Part::ToolResult { id, content, .. } = p {
                let content = match content {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                out.push(json!({"role": "tool", "tool_call_id": id, "content": content}));
            }
        }
        let text = joined(&turn.parts);
        let calls: Vec<Value> = turn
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
        let role = match turn.role {
            Role::System => "system",
            Role::Assistant => "assistant",
            Role::User | Role::Tool => "user",
        };
        if calls.is_empty() {
            if turn.parts.iter().any(|p| matches!(p, Part::Text(_))) {
                out.push(json!({"role": role, "content": text}));
            }
        } else {
            out.push(json!({"role": role, "content": text, "tool_calls": calls}));
        }
    }
    out
}

fn chat_body(r: &ChatRequest, model: &str) -> Value {
    let mut body = Map::new();
    body.insert("model".into(), model.into());
    body.insert("messages".into(), messages(r).into());
    body.insert("stream".into(), false.into());
    if !r.tools.is_empty() {
        let tools: Vec<Value> = r
            .tools
            .iter()
            .map(|t| {
                json!({"type": "function", "function": {"name": t.name,
                       "description": t.description, "parameters": t.schema}})
            })
            .collect();
        body.insert("tools".into(), tools.into());
        let choice = match &r.tool_choice {
            ToolChoice::Auto => json!("auto"),
            ToolChoice::None => json!("none"),
            ToolChoice::Any => json!("required"),
            ToolChoice::Named(n) => json!({"type": "function", "function": {"name": n}}),
        };
        body.insert("tool_choice".into(), choice);
    }
    if let Some(n) = r.max_tokens {
        body.insert("max_tokens".into(), n.into());
    }
    if !r.stop.is_empty() {
        body.insert("stop".into(), r.stop.clone().into());
    }
    if let Some(t) = r.temperature {
        body.insert("temperature".into(), f64::from(t).into());
    }
    if let Some(s) = &r.response_schema {
        body.insert(
            "response_format".into(),
            json!({"type": "json_schema", "json_schema": {"name": "response", "schema": s}}),
        );
    }
    Value::Object(body)
}

fn count(v: &Value) -> Option<u32> {
    v.as_u64().and_then(|n| u32::try_from(n).ok())
}

fn chat_events(r: &ChatRequest, answer: &Value) -> Result<Vec<ChatEvent>, AiError> {
    let choice = &answer["choices"][0];
    let message = &choice["message"];
    if !message.is_object() {
        return Err(unavailable("its answer holds no message"));
    }
    let text = message["content"].as_str().unwrap_or_default();
    let mut events = vec![ChatEvent::Start];
    events.extend(stub::chunks(text).into_iter().map(ChatEvent::Text));
    let mut said = estimate_tokens(text);
    let calls = message["tool_calls"].as_array();
    for (i, call) in calls.into_iter().flatten().enumerate() {
        let name = call["function"]["name"]
            .as_str()
            .filter(|n| !n.is_empty())
            .ok_or_else(|| unavailable("a tool call has no name"))?;
        let arguments = call["function"]["arguments"].as_str().unwrap_or("{}");
        if !serde_json::from_str::<Value>(arguments).is_ok_and(|v| within_depth(&v, MAX_DEPTH)) {
            return Err(unavailable("a tool call's arguments are not usable JSON"));
        }
        let id = call["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map_or_else(|| format!("call_{i}"), str::to_string);
        said = said.saturating_add(estimate_tokens(arguments));
        events.extend(
            stub::chunks(arguments)
                .into_iter()
                .map(|a| ChatEvent::ToolCall {
                    id: id.clone(),
                    name: name.to_string(),
                    arguments: a,
                }),
        );
    }
    let called = calls.is_some_and(|c| !c.is_empty());
    let reason = match choice["finish_reason"].as_str() {
        Some("length") => StopReason::MaxTokens,
        Some("content_filter") => StopReason::ContentFilter,
        _ if called => StopReason::ToolUse,
        _ => StopReason::End,
    };
    events.push(ChatEvent::Stop {
        reason,
        usage: Usage {
            input: count(&answer["usage"]["prompt_tokens"]).unwrap_or_else(|| r.input_tokens()),
            output: count(&answer["usage"]["completion_tokens"]).unwrap_or(said),
        },
    });
    Ok(events)
}

#[async_trait::async_trait]
impl Backend for OpenAiCompatible {
    async fn chat(&self, _sb: &SandboxId, r: &ChatRequest) -> Result<Vec<ChatEvent>, AiError> {
        let body = chat_body(r, self.model(&r.model));
        chat_events(r, &self.post("/chat/completions", &body).await?)
    }

    async fn embed(
        &self,
        _sb: &SandboxId,
        model: &str,
        input: &[String],
        dims: usize,
    ) -> Result<Vec<Vec<f32>>, AiError> {
        let body = json!({"model": self.model(model), "input": input, "dimensions": dims,
                          "encoding_format": "float"});
        let answer = self.post("/embeddings", &body).await?;
        let data = answer["data"]
            .as_array()
            .filter(|d| d.len() == input.len())
            .ok_or_else(|| unavailable("it did not answer with one embedding per input"))?;
        data.iter()
            .map(|d| {
                let v: Vec<f32> = serde_json::from_value(d["embedding"].clone())
                    .map_err(|_| unavailable("an embedding is not a list of numbers"))?;
                if v.len() != dims {
                    return Err(unavailable(format!(
                        "its model returns {} numbers where {dims} were asked for",
                        v.len()
                    )));
                }
                Ok(v)
            })
            .collect()
    }
}

/// Stands in when the settings are unusable, so that a mistake never turns into stub replies.
pub(crate) struct Misconfigured(pub String);

#[async_trait::async_trait]
impl Backend for Misconfigured {
    async fn chat(&self, _sb: &SandboxId, _r: &ChatRequest) -> Result<Vec<ChatEvent>, AiError> {
        Err(unavailable(&self.0))
    }

    async fn embed(
        &self,
        _sb: &SandboxId,
        _model: &str,
        _input: &[String],
        _dims: usize,
    ) -> Result<Vec<Vec<f32>>, AiError> {
        Err(unavailable(&self.0))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn config(pairs: &[(&str, &str)]) -> Result<Config, String> {
        Config::from_vars(|k| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        })
    }

    #[test]
    fn only_loopback_without_permission() {
        for ok in [
            "http://127.0.0.1:11434/v1",
            "http://localhost/v1/",
            "http://127.9.9.9:1",
            "http://[::1]:8000/v1",
            "http://[::ffff:127.0.0.1]:8000",
        ] {
            assert!(
                config(&[("MCLE_AI_URL", ok)]).unwrap().url.is_some(),
                "{ok}"
            );
        }
        for bad in [
            "https://127.0.0.1/v1",
            "http://example.com/v1",
            "http://10.0.0.1/v1",
            "http://0.0.0.0:1",
            "http://169.254.169.254/",
            "http://localhost.example.com/",
            "http://127.0.0.1@example.com/",
            "http://user:pw@127.0.0.1/",
            "http://[::2]/",
            "http:///v1",
            "127.0.0.1:11434",
        ] {
            assert!(config(&[("MCLE_AI_URL", bad)]).is_err(), "{bad}");
        }
        let remote = config(&[
            ("MCLE_AI_URL", "http://host.docker.internal:11434/v1"),
            ("MCLE_AI_ALLOW_REMOTE", "1"),
        ])
        .unwrap();
        assert!(!remote.url.unwrap().is_loopback());
        let mapped = config(&[("MCLE_AI_MODEL_MAP", "a=b, *=c")]).unwrap();
        assert_eq!(mapped.models.get("*").map(String::as_str), Some("c"));
        assert!(config(&[("MCLE_AI_MODEL_MAP", "a")]).is_err());
    }
}
