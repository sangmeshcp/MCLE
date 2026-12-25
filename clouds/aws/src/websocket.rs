//! API Gateway WebSocket APIs: AWS's limits, route selection and the registry of open
//! connections that the invoke URL facade fills and the management API reads.
//!
//! Connections live in memory only, per emulator and sandbox.

use mcle_sdk::{Host, Message, SandboxId, UpgradeLimits};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;
use time::OffsetDateTime;
use tokio::sync::mpsc;

/// AWS quotas for WebSocket APIs.
pub const LIMITS: UpgradeLimits = UpgradeLimits {
    max_frame: 32 * 1024,
    max_message: 128 * 1024,
    idle: Duration::from_secs(10 * 60),
    lifetime: Duration::from_secs(2 * 60 * 60),
};

/// Messages that may wait for a connection that is not reading.
const QUEUE: usize = 256;

/// What the management API asks of a connection.
#[derive(Debug)]
pub enum Command {
    Send(Message),
    Close,
}

#[derive(Debug)]
pub struct Connection {
    pub account: String,
    pub region: String,
    pub api_id: String,
    pub stage: String,
    pub connected_at: OffsetDateTime,
    pub source_ip: String,
    pub user_agent: String,
    last_active: Mutex<OffsetDateTime>,
    commands: mpsc::Sender<Command>,
}

impl Connection {
    /// A connection and the receiver its session serves.
    pub fn new(
        account: &str,
        region: &str,
        api_id: &str,
        stage: &str,
        connected_at: OffsetDateTime,
        source_ip: &str,
        user_agent: &str,
    ) -> (Arc<Connection>, mpsc::Receiver<Command>) {
        let (commands, receiver) = mpsc::channel(QUEUE);
        let c = Connection {
            account: account.into(),
            region: region.into(),
            api_id: api_id.into(),
            stage: stage.into(),
            connected_at,
            source_ip: source_ip.into(),
            user_agent: user_agent.into(),
            last_active: Mutex::new(connected_at),
            commands,
        };
        (Arc::new(c), receiver)
    }

    pub fn last_active(&self) -> OffsetDateTime {
        *self
            .last_active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub fn touch(&self, now: OffsetDateTime) {
        *self
            .last_active
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = now;
    }

    /// `false` when the queue is full. A closed session counts as delivered: the caller finds
    /// it gone on the next call.
    pub fn command(&self, c: Command) -> bool {
        !matches!(
            self.commands.try_send(c),
            Err(mpsc::error::TrySendError::Full(_))
        )
    }

    /// Whether the session still listens.
    pub fn open(&self) -> bool {
        !self.commands.is_closed()
    }
}

type Key = (usize, SandboxId, String);

fn registry() -> std::sync::MutexGuard<'static, HashMap<Key, Arc<Connection>>> {
    static OPEN: OnceLock<Mutex<HashMap<Key, Arc<Connection>>>> = OnceLock::new();
    OPEN.get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Tells emulators in one process apart.
fn key(host: &Host, sb: &SandboxId, id: &str) -> Key {
    (
        Arc::as_ptr(&host.state).cast::<u8>() as usize,
        sb.clone(),
        id.to_string(),
    )
}

/// Keeps a connection listed until dropped.
#[derive(Debug)]
pub struct Registration(Key);

impl Drop for Registration {
    fn drop(&mut self) {
        registry().remove(&self.0);
    }
}

pub fn register(host: &Host, sb: &SandboxId, id: &str, c: Arc<Connection>) -> Registration {
    let k = key(host, sb, id);
    registry().insert(k.clone(), c);
    Registration(k)
}

/// The open connection with this id.
pub fn connection(host: &Host, sb: &SandboxId, id: &str) -> Option<Arc<Connection>> {
    registry()
        .get(&key(host, sb, id))
        .filter(|c| c.open())
        .cloned()
}

/// Forgets a connection that is being closed, so that it is gone at once.
pub fn remove(host: &Host, sb: &SandboxId, id: &str) {
    registry().remove(&key(host, sb, id));
}

/// A property of the message body, as text.
fn property<'a>(body: &'a Value, path: &str) -> Option<std::borrow::Cow<'a, str>> {
    let mut v = body;
    for segment in path.split('.') {
        v = v.get(segment)?;
    }
    match v {
        Value::String(s) => Some(s.as_str().into()),
        Value::Number(n) => Some(n.to_string().into()),
        Value::Bool(b) => Some(b.to_string().into()),
        _ => None,
    }
}

/// Whether a route selection expression is one this module evaluates:
/// `$request.body.<path>`, or text with `${request.body.<path>}` parts.
pub fn selection_expression(expr: &str) -> bool {
    if let Some(path) = expr.strip_prefix("$request.body.") {
        return !path.is_empty() && !path.contains(['$', '{', '}', ' ']);
    }
    let mut rest = expr;
    let mut any = false;
    while let Some((_, after)) = rest.split_once("${request.body.") {
        match after.split_once('}') {
            Some((path, tail)) if !path.is_empty() && !path.contains(['$', '{', ' ']) => {
                any = true;
                rest = tail;
            }
            _ => return false,
        }
    }
    any && !rest.contains('$')
}

/// The route key a message selects. `None` when the body is not JSON or lacks a property.
pub fn select_route(expr: &str, message: &str) -> Option<String> {
    // The parser refuses bodies nested more than 128 deep.
    let body: Value = serde_json::from_str(message).ok()?;
    if let Some(path) = expr.strip_prefix("$request.body.") {
        return property(&body, path).map(|v| v.into_owned());
    }
    let mut out = String::new();
    let mut rest = expr;
    while let Some((literal, after)) = rest.split_once("${request.body.") {
        let (path, tail) = after.split_once('}')?;
        out.push_str(literal);
        out.push_str(&property(&body, path)?);
        rest = tail;
    }
    out.push_str(rest);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection() {
        let m = r#"{"action":"send","a":{"b":2}}"#;
        assert_eq!(
            select_route("$request.body.action", m).as_deref(),
            Some("send")
        );
        assert_eq!(
            select_route("${request.body.action}/${request.body.a.b}", m).as_deref(),
            Some("send/2")
        );
        assert_eq!(select_route("$request.body.none", m), None);
        assert_eq!(select_route("$request.body.a", m), None);
        assert_eq!(select_route("$request.body.action", "plain text"), None);
        let deep = format!(
            "{{\"action\":{}1{}}}",
            "[".repeat(30_000),
            "]".repeat(30_000)
        );
        assert_eq!(select_route("$request.body.action", &deep), None);
        for ok in [
            "$request.body.action",
            "x-${request.body.a}-${request.body.b.c}",
        ] {
            assert!(selection_expression(ok), "{ok}");
        }
        for bad in [
            "$request.method",
            "${request.body.}",
            "action",
            "$request.body.",
        ] {
            assert!(!selection_expression(bad), "{bad}");
        }
    }
}
