//! Connection upgrades for data-plane facades (RFC 0015). The gateway owns the transport; a
//! facade sees a stream of messages.

use crate::error::CloudError;
use bytes::Bytes;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    Text(String),
    Binary(Bytes),
}

impl Message {
    pub fn len(&self) -> usize {
        match self {
            Message::Text(s) => s.len(),
            Message::Binary(b) => b.len(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// One open connection, as whole messages.
#[async_trait::async_trait]
pub trait Duplex: Send {
    /// `None` once the connection is closed, by either side or by a limit. Cancel-safe.
    async fn recv(&mut self) -> Option<Message>;
    async fn send(&mut self, message: Message) -> Result<(), CloudError>;
    /// Sends a close frame with `code`; later calls do nothing.
    async fn close(&mut self, code: u16);
    /// The code the connection closed with, once it has.
    fn close_code(&self) -> Option<u16> {
        None
    }
}

/// The limits the gateway holds a connection to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpgradeLimits {
    /// Largest incoming frame, in bytes.
    pub max_frame: usize,
    /// Largest incoming message, in bytes.
    pub max_message: usize,
    /// Closed when nothing is received or sent for this long.
    pub idle: Duration,
    /// Closed this long after it opened, however busy.
    pub lifetime: Duration,
}

impl Default for UpgradeLimits {
    fn default() -> Self {
        UpgradeLimits {
            max_frame: 64 * 1024,
            max_message: 1024 * 1024,
            idle: Duration::from_secs(600),
            lifetime: Duration::from_secs(7200),
        }
    }
}

/// The work of an accepted connection. It may be dropped at any await point.
pub type Session =
    Box<dyn FnOnce(Box<dyn Duplex>) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

/// A facade's acceptance of an upgrade.
pub struct Upgrade {
    /// The subprotocol to accept, which the client must have offered.
    pub protocol: Option<String>,
    /// Extra headers of the `101` response.
    pub headers: Vec<(String, String)>,
    pub limits: UpgradeLimits,
    pub session: Session,
}

impl Upgrade {
    pub fn new<F, Fut>(session: F) -> Self
    where
        F: FnOnce(Box<dyn Duplex>) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Upgrade {
            protocol: None,
            headers: Vec::new(),
            limits: UpgradeLimits::default(),
            session: Box::new(move |duplex| Box::pin(session(duplex))),
        }
    }
}

impl std::fmt::Debug for Upgrade {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Upgrade")
            .field("protocol", &self.protocol)
            .field("headers", &self.headers)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}
