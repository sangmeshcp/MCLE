#![forbid(unsafe_code)]
//! Model calls (RFC 0014). The engine knows no vendor model IDs or wire formats; facades
//! translate. Replies come from a scripted rule, else from the [`Backend`].

mod admin;
mod backend;
mod rules;
mod schema;
mod stub;
mod types;

pub use admin::admin;
pub use backend::{BackendUrl, Config, OpenAiCompatible, HOP_HEADER};
pub use rules::{Rule, RuleError, ScriptedCall};
pub use stub::{response_id, StubBackend};
pub use types::*;

use mcle_sdk::{CloudError, Host, SandboxId};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, OnceLock};
use time::format_description::well_known::Rfc3339;

pub type AiError = CloudError;

const CALLS: &str = "ai-calls";
const MAX_CALLS: usize = 200;
/// A captured request larger than this is kept without its content.
const MAX_CAPTURE: usize = 64 * 1024;

static WRITE: Mutex<()> = Mutex::new(());

#[async_trait::async_trait]
pub trait Backend: Send + Sync {
    async fn chat(&self, sb: &SandboxId, r: &ChatRequest) -> Result<Vec<ChatEvent>, AiError>;
    async fn embed(
        &self,
        sb: &SandboxId,
        model: &str,
        input: &[String],
        dims: usize,
    ) -> Result<Vec<Vec<f32>>, AiError>;
    /// Whether answers are made up by MCLE, which the coverage report says.
    fn is_stub(&self) -> bool {
        false
    }
}

/// An answer, and whether no model produced it.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer<T> {
    pub value: T,
    pub stubbed: bool,
}

pub struct AiEngine {
    host: Host,
    backend: Arc<dyn Backend>,
    capture: bool,
}

impl AiEngine {
    /// The backend the `MCLE_AI_*` variables name, read once per process.
    pub fn new(host: &Host) -> Self {
        static CONFIG: OnceLock<Result<Config, String>> = OnceLock::new();
        let backend: Arc<dyn Backend> = match CONFIG.get_or_init(Config::from_env) {
            Ok(c) => match &c.url {
                Some(url) => Arc::new(OpenAiCompatible::new(url.clone(), c.clone())),
                None => Arc::new(StubBackend),
            },
            Err(e) => Arc::new(backend::Misconfigured(e.clone())),
        };
        Self::with_backend(
            host,
            backend,
            std::env::var("MCLE_AI_CAPTURE").as_deref() != Ok("0"),
        )
    }

    pub fn with_backend(host: &Host, backend: Arc<dyn Backend>, capture: bool) -> Self {
        AiEngine {
            host: host.clone(),
            backend,
            capture,
        }
    }

    pub async fn chat(
        &self,
        sb: &SandboxId,
        r: ChatRequest,
    ) -> Result<Answer<Vec<ChatEvent>>, AiError> {
        r.check()?;
        self.capture(sb, "chat", &r.model, || {
            serde_json::to_value(&r).unwrap_or_default()
        });
        let said = r.last_user_text();
        if let Some(rule) = rules::take(&self.host, sb, &r.model, &said, false) {
            return Ok(Answer {
                value: rule.events(&r)?,
                stubbed: true,
            });
        }
        Ok(Answer {
            value: self.backend.chat(sb, &r).await?,
            stubbed: self.backend.is_stub(),
        })
    }

    /// Vectors of `dims` numbers, one per input.
    pub async fn embed(
        &self,
        sb: &SandboxId,
        model: &str,
        input: &[String],
        dims: usize,
    ) -> Result<Answer<Vec<Vec<f32>>>, AiError> {
        check_embed(input, dims)?;
        self.capture(sb, "embed", model, || json!({"input": input, "dims": dims}));
        let said = input.join("\n");
        if let Some(rule) = rules::take(&self.host, sb, model, &said, true) {
            if let Some(e) = rule.error {
                return Err(e.to_cloud());
            }
        }
        Ok(Answer {
            value: self.backend.embed(sb, model, input, dims).await?,
            stubbed: self.backend.is_stub(),
        })
    }

    /// The whole reply, for a call that does not stream. A failure part way fails the call.
    pub fn collect(events: Vec<ChatEvent>) -> Result<ChatResponse, AiError> {
        let mut parts: Vec<Part> = Vec::new();
        // Argument chunks are joined before they are parsed.
        let mut call: Option<(String, String, String)> = None;
        fn close(
            call: &mut Option<(String, String, String)>,
            parts: &mut Vec<Part>,
        ) -> Result<(), AiError> {
            if let Some((id, name, args)) = call.take() {
                let arguments = if args.is_empty() {
                    json!({})
                } else {
                    serde_json::from_str(&args)
                        .map_err(|_| CloudError::internal("the tool arguments are not JSON"))?
                };
                parts.push(Part::ToolCall {
                    id,
                    name,
                    arguments,
                });
            }
            Ok(())
        }
        for event in events {
            match event {
                ChatEvent::Start => {}
                ChatEvent::Text(t) => {
                    close(&mut call, &mut parts)?;
                    match parts.last_mut() {
                        Some(Part::Text(have)) => have.push_str(&t),
                        _ => parts.push(Part::Text(t)),
                    }
                }
                ChatEvent::ToolCall {
                    id,
                    name,
                    arguments,
                } => match &mut call {
                    Some((have, _, args)) if *have == id => args.push_str(&arguments),
                    _ => {
                        close(&mut call, &mut parts)?;
                        call = Some((id, name, arguments));
                    }
                },
                ChatEvent::Stop { reason, usage } => {
                    close(&mut call, &mut parts)?;
                    return Ok(ChatResponse {
                        parts,
                        stop: reason,
                        usage,
                    });
                }
                ChatEvent::Error(e) => return Err(e),
            }
        }
        Err(CloudError::internal("the reply ended without a stop"))
    }

    fn capture(&self, sb: &SandboxId, kind: &str, model: &str, request: impl FnOnce() -> Value) {
        if !self.capture {
            return;
        }
        let mut request = request();
        let size = request.to_string().len();
        if size > MAX_CAPTURE {
            request = json!({"truncated": true, "bytes": size});
        }
        let _guard = WRITE.lock().unwrap_or_else(|p| p.into_inner());
        let have = self.host.state.list(CALLS, sb, "");
        let next = have
            .iter()
            .filter_map(|(k, _)| k.parse::<u64>().ok())
            .max()
            .map_or(0, |n| n + 1);
        if have.len() >= MAX_CALLS {
            let mut keys: Vec<&String> = have.iter().map(|(k, _)| k).collect();
            keys.sort();
            for k in keys.iter().take(have.len() + 1 - MAX_CALLS) {
                self.host.state.delete(CALLS, sb, k);
            }
        }
        let time = self.host.clock.now().format(&Rfc3339).unwrap_or_default();
        self.host.state.put(
            CALLS,
            sb,
            &format!("{next:020}"),
            json!({"kind": kind, "model": model, "time": time, "request": request}),
        );
    }

    pub fn clear_calls(host: &Host, sb: &SandboxId) {
        let _guard = WRITE.lock().unwrap_or_else(|p| p.into_inner());
        for (k, _) in host.state.list(CALLS, sb, "") {
            host.state.delete(CALLS, sb, &k);
        }
    }

    /// The captured calls of `sb`, oldest first.
    pub fn calls(host: &Host, sb: &SandboxId) -> Vec<Value> {
        let mut rows = host.state.list(CALLS, sb, "");
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        rows.into_iter().map(|(_, v)| v).collect()
    }
}
