//! Read-only views of what code under test sent, for `/_mcle/messages` and
//! `/_mcle/invocations` (RFC 0007). Services and wire servers opt in; the defaults see nothing.
//!
//! Implementations must not change any resource: no consuming, no change to visibility
//! timeouts, receive counts, cursors or acknowledgements. Message bodies and function payloads
//! are returned as stored. Secrets and key material must never be reported.

use crate::cloud::CloudId;
use crate::context::SandboxId;
use time::OffsetDateTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerKind {
    Queue,
    Stream,
}

/// A queue, subscription or stream that holds messages.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Container {
    /// `None` for a store that no one cloud owns, such as a Kafka topic.
    pub cloud: Option<CloudId>,
    pub service: String,
    pub kind: ContainerKind,
    pub name: String,
    /// Unique within the source; what [`Inspector::messages`] takes.
    pub id: String,
}

impl Container {
    pub fn new(
        cloud: Option<CloudId>,
        service: impl Into<String>,
        kind: ContainerKind,
        name: impl Into<String>,
        id: impl Into<String>,
    ) -> Self {
        Container {
            cloud,
            service: service.into(),
            kind,
            name: name.into(),
            id: id.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageState {
    Visible,
    InFlight,
    Delayed,
}

#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct InspectedMessage {
    pub id: String,
    /// The payload as the producer sent it.
    pub body: Vec<u8>,
    /// Attributes or headers the producer set.
    pub attributes: Vec<(String, String)>,
    /// Partition key.
    pub key: Option<Vec<u8>>,
    pub time: Option<OffsetDateTime>,
    /// Queues only.
    pub state: Option<MessageState>,
    pub receives: Option<u32>,
    /// Streams only.
    pub partition: Option<u32>,
    pub offset: Option<u64>,
}

impl InspectedMessage {
    pub fn new(id: impl Into<String>, body: impl Into<Vec<u8>>) -> Self {
        InspectedMessage {
            id: id.into(),
            body: body.into(),
            ..Default::default()
        }
    }
}

/// One finished function call.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct InspectedInvocation {
    /// The function's identifier: an ARN, resource ID or name.
    pub function: String,
    pub request_id: String,
    pub time: Option<OffsetDateTime>,
    pub payload: Vec<u8>,
    /// What the function returned, or its error document.
    pub result: Vec<u8>,
    /// Error type when the function failed.
    pub error: Option<String>,
    pub logs: String,
    pub duration_ms: u64,
    /// The payload, result or logs were cut to the capture limit.
    pub truncated: bool,
}

pub trait Inspector: Send + Sync {
    /// The message containers in `sandbox`.
    fn containers(&self, sandbox: &SandboxId) -> Vec<Container> {
        let _ = sandbox;
        Vec::new()
    }

    /// The newest `limit` messages of the container `id`, oldest first.
    fn messages(&self, sandbox: &SandboxId, id: &str, limit: usize) -> Vec<InspectedMessage> {
        let _ = (sandbox, id, limit);
        Vec::new()
    }

    /// The function calls captured in `sandbox`, oldest first, with the name of each.
    fn invocations(&self, sandbox: &SandboxId) -> Vec<(String, InspectedInvocation)> {
        let _ = sandbox;
        Vec::new()
    }

    /// The mail and text messages captured in `sandbox` (RFC 0011), oldest first, as the rows
    /// `GET /_mcle/mailbox` reports. With `clear`, they are also removed.
    fn mailbox(&self, sandbox: &SandboxId, clear: bool) -> Vec<serde_json::Value> {
        let _ = (sandbox, clear);
        Vec::new()
    }

    /// Drops captured history (all sandboxes when `None`) after a reset. Resources are not
    /// touched; resetting those is the state store's job.
    fn forget(&self, sandbox: Option<&SandboxId>) {
        let _ = sandbox;
    }
}
