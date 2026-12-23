//! Scripted replies, per sandbox. The first rule that matches wins.

use crate::{stub, AiError, ChatEvent, ChatRequest, StopReason, MAX_DEPTH};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::util::glob_match;
use mcle_sdk::{CloudError, Host, SandboxId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Mutex;

const RULES: &str = "ai-rules";
const KEY: &str = "rules";
pub(crate) const MAX_RULES: usize = 1000;
const MAX_REPLY: usize = 64 * 1024;

static WRITE: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptedCall {
    pub name: String,
    #[serde(default)]
    pub arguments: Value,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleError {
    /// The vendor's error code. The facade picks one from `status` when empty.
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub status: u16,
    #[serde(default)]
    pub message: String,
    /// Pieces of the reply sent before the failure; 0 refuses the call.
    #[serde(default)]
    pub after_chunks: usize,
}

impl RuleError {
    pub(crate) fn to_cloud(&self) -> CloudError {
        let status = match self.status {
            400..=599 => self.status,
            _ => 500,
        };
        let kind = match status {
            429 => ErrorKind::Throttled,
            403 => ErrorKind::AccessDenied,
            404 => ErrorKind::NotFound,
            400..=499 => ErrorKind::InvalidArgument,
            _ => ErrorKind::Internal,
        };
        let message = if self.message.is_empty() {
            "MCLE: scripted error".to_string()
        } else {
            self.message.clone()
        };
        CloudError::new(kind, message)
            .with_code(self.code.clone())
            .with_status(status)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// Glob over the model ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Text the last user message must contain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contains: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call: Option<ScriptedCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RuleError>,
    /// The reply ends as one a content filter cut off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub content_filter: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub times: Option<u32>,
}

impl Rule {
    pub(crate) fn check(&self) -> Result<(), AiError> {
        let bad = |m: &str| Err(CloudError::invalid(m.to_string()));
        if self.reply.is_some() && self.tool_call.is_some() {
            return bad("a rule has a reply or a tool_call, not both");
        }
        if self.reply.is_none()
            && self.tool_call.is_none()
            && self.error.is_none()
            && !self.content_filter
        {
            return bad("a rule needs a reply, a tool_call, an error or content_filter");
        }
        if serde_json::to_string(self).map_or(true, |s| s.len() > MAX_REPLY) {
            return bad("a rule is too large");
        }
        if self
            .tool_call
            .as_ref()
            .is_some_and(|c| !crate::within_depth(&c.arguments, MAX_DEPTH))
        {
            return bad("the tool call's arguments are nested too deeply");
        }
        Ok(())
    }

    pub(crate) fn events(&self, r: &ChatRequest) -> Result<Vec<ChatEvent>, AiError> {
        let failure = self.error.as_ref();
        if let Some(e) = failure.filter(|e| e.after_chunks == 0) {
            return Err(e.to_cloud());
        }
        let mut events = match (&self.tool_call, &self.reply) {
            (Some(c), _) => stub::tool_events(r, &c.name, &c.arguments.to_string()),
            (None, Some(t)) => stub::text_events(r, t.clone()),
            (None, None) => stub::text_events(r, format!("stub:{}", &r.fingerprint()[..16])),
        };
        if self.content_filter {
            if let Some(ChatEvent::Stop { reason, .. }) = events.last_mut() {
                *reason = StopReason::ContentFilter;
            }
        }
        if let Some(e) = failure {
            events.pop();
            events.truncate(1usize.saturating_add(e.after_chunks));
            events.push(ChatEvent::Error(e.to_cloud()));
        }
        Ok(events)
    }
}

fn load(host: &Host, sb: &SandboxId) -> Vec<Rule> {
    host.state
        .get(RULES, sb, KEY)
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

fn save(host: &Host, sb: &SandboxId, rules: &[Rule]) {
    if let Ok(v) = serde_json::to_value(rules) {
        host.state.put(RULES, sb, KEY, v);
    }
}

pub(crate) fn list(host: &Host, sb: &SandboxId) -> Vec<Rule> {
    load(host, sb)
}

pub(crate) fn add(host: &Host, sb: &SandboxId, new: Vec<Rule>) -> Result<usize, AiError> {
    for r in &new {
        r.check()?;
    }
    let _guard = WRITE.lock().unwrap_or_else(|p| p.into_inner());
    let mut rules = load(host, sb);
    if rules.len().saturating_add(new.len()) > MAX_RULES {
        return Err(CloudError::invalid(format!(
            "a sandbox holds at most {MAX_RULES} rules"
        )));
    }
    rules.extend(new);
    save(host, sb, &rules);
    Ok(rules.len())
}

pub(crate) fn clear(host: &Host, sb: &SandboxId) {
    let _guard = WRITE.lock().unwrap_or_else(|p| p.into_inner());
    host.state.delete(RULES, sb, KEY);
}

/// The first matching rule, counting the use.
pub(crate) fn take(
    host: &Host,
    sb: &SandboxId,
    model: &str,
    said: &str,
    errors_only: bool,
) -> Option<Rule> {
    let _guard = WRITE.lock().unwrap_or_else(|p| p.into_inner());
    let mut rules = load(host, sb);
    let at = rules.iter().position(|r| {
        r.times != Some(0)
            && (!errors_only || r.error.is_some())
            && r.model.as_ref().is_none_or(|p| glob_match(p, model))
            && r.contains
                .as_ref()
                .is_none_or(|c| said.contains(c.as_str()))
    })?;
    let found = rules[at].clone();
    if let Some(n) = rules[at].times.as_mut() {
        *n -= 1;
        save(host, sb, &rules);
    }
    Some(found)
}
