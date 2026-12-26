//! The wire part of an upgrade (RFC 6455): the `101` handshake and, through
//! `tokio-tungstenite`, the framing of messages.

use super::Activity;
use base64::Engine as _;
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http::request::Parts;
use http::{header, HeaderName, HeaderValue, Response, StatusCode};
use http_body_util::Full;
use hyper::upgrade::Upgraded;
use hyper_util::rt::TokioIo;
use mcle_sdk::{CloudError, Duplex, Message, UpgradeLimits};
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::error::{Error, ProtocolError};
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::Message as Wire;
use tokio_tungstenite::WebSocketStream;

/// The one protocol version of RFC 6455.
pub(crate) const VERSION: &str = "13";
/// What a connection buffers to read, whatever its message limit.
const READ_BUFFER: usize = 8 * 1024;
/// How long the peer gets to finish a closing handshake.
const CLOSE_WAIT: Duration = Duration::from_secs(1);
/// A close frame without a status code, and a connection lost without one.
const NO_STATUS: u16 = 1005;
const ABNORMAL: u16 = 1006;

/// The stream of an accepted connection, once the response has been written. `None` when the
/// client did not complete the upgrade.
pub(crate) type Pending = Pin<Box<dyn Future<Output = Option<Box<dyn Duplex>>> + Send>>;

/// What the handshake response carries and the framing enforces.
pub(crate) struct Handshake {
    pub protocol: Option<String>,
    pub headers: Vec<(String, String)>,
    pub limits: UpgradeLimits,
    /// Marked on every frame received, so that pings keep a connection open.
    pub activity: Activity,
}

/// Rejects a handshake before the service is asked to accept it.
pub(crate) fn check(headers: &[(String, String)]) -> Result<(), CloudError> {
    let header = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.trim())
    };
    if header("sec-websocket-version") != Some(VERSION) {
        return Err(CloudError::invalid("Sec-WebSocket-Version must be 13")
            .with_code("BadRequestException")
            .with_status(426));
    }
    let key = header("sec-websocket-key")
        .and_then(|k| base64::engine::general_purpose::STANDARD.decode(k).ok());
    if key.is_none_or(|k| k.len() != 16) {
        return Err(
            CloudError::invalid("Sec-WebSocket-Key must be 16 bytes in base64")
                .with_code("BadRequestException"),
        );
    }
    Ok(())
}

/// The `101` response to a checked handshake, and the stream it leads to.
pub(crate) fn accept(parts: Parts, handshake: Handshake) -> (Response<Full<Bytes>>, Pending) {
    let key = parts
        .headers
        .get(header::SEC_WEBSOCKET_KEY)
        .map(|v| v.as_bytes().trim_ascii().to_vec())
        .unwrap_or_default();
    let mut response = Response::new(Full::new(Bytes::new()));
    *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    let headers = response.headers_mut();
    for (name, value) in &handshake.headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            headers.append(name, value);
        }
    }
    headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    headers.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
    if let Ok(v) = HeaderValue::from_str(&derive_accept_key(&key)) {
        headers.insert(header::SEC_WEBSOCKET_ACCEPT, v);
    }
    headers.remove(header::SEC_WEBSOCKET_PROTOCOL);
    if let Some(Ok(v)) = handshake.protocol.as_deref().map(HeaderValue::from_str) {
        headers.insert(header::SEC_WEBSOCKET_PROTOCOL, v);
    }
    let on = hyper::upgrade::on(http::Request::from_parts(parts, ()));
    let pending = Box::pin(async move {
        let upgraded = on.await.ok()?;
        // Oversized frames and messages are refused from their headers, before buffering.
        let config = WebSocketConfig::default()
            .read_buffer_size(READ_BUFFER)
            .write_buffer_size(0)
            .max_frame_size(Some(handshake.limits.max_frame))
            .max_message_size(Some(handshake.limits.max_message));
        let stream =
            WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, Some(config))
                .await;
        let socket = Socket {
            stream,
            activity: handshake.activity,
            code: None,
            done: false,
        };
        Some(Box::new(socket) as Box<dyn Duplex>)
    });
    (response, pending)
}

struct Socket {
    stream: WebSocketStream<TokioIo<Upgraded>>,
    activity: Activity,
    /// The code the connection closed with.
    code: Option<u16>,
    done: bool,
}

impl Socket {
    /// Reads what is left, so that the peer gets the close frame rather than a reset.
    async fn drain(&mut self) {
        let _ = timeout(CLOSE_WAIT, async {
            while let Some(Ok(_)) = self.stream.next().await {}
            let _ = tokio::io::copy(self.stream.get_mut(), &mut tokio::io::sink()).await;
        })
        .await;
    }

    async fn end(&mut self, code: u16) {
        if self.done {
            return;
        }
        self.done = true;
        self.code.get_or_insert(code);
        let frame = CloseFrame {
            code: CloseCode::from(code),
            reason: "".into(),
        };
        if self.stream.close(Some(frame)).await.is_ok() {
            self.drain().await;
        }
    }
}

/// The close code a peer that broke the protocol is told.
fn violation(e: &Error) -> Option<u16> {
    match e {
        Error::Capacity(_) => Some(1009),
        Error::Utf8(_) => Some(1007),
        Error::Protocol(ProtocolError::ResetWithoutClosingHandshake) => None,
        Error::Protocol(_) => Some(1002),
        _ => None,
    }
}

#[async_trait::async_trait]
impl Duplex for Socket {
    async fn recv(&mut self) -> Option<Message> {
        while !self.done {
            let next = self.stream.next().await;
            self.activity.touch();
            match next {
                Some(Ok(Wire::Text(t))) => return Some(Message::Text(t.as_str().to_string())),
                Some(Ok(Wire::Binary(b))) => return Some(Message::Binary(b)),
                Some(Ok(Wire::Close(frame))) => {
                    self.code = Some(frame.map_or(NO_STATUS, |f| u16::from(f.code)));
                    self.done = true;
                    // The reply is already queued; reading on sends it.
                    self.drain().await;
                }
                // Pings are answered by the library.
                Some(Ok(_)) => {}
                Some(Err(e)) => match violation(&e) {
                    Some(code) => self.end(code).await,
                    None => {
                        self.done = true;
                        self.code.get_or_insert(ABNORMAL);
                    }
                },
                None => {
                    self.done = true;
                    self.code.get_or_insert(ABNORMAL);
                }
            }
        }
        None
    }

    async fn send(&mut self, message: Message) -> Result<(), CloudError> {
        let wire = match message {
            Message::Text(t) => Wire::text(t),
            Message::Binary(b) => Wire::binary(b),
        };
        if self.done || self.stream.send(wire).await.is_err() {
            return Err(CloudError::not_found("the connection is closed").with_status(410));
        }
        Ok(())
    }

    async fn close(&mut self, code: u16) {
        self.end(code).await;
    }

    fn close_code(&self) -> Option<u16> {
        self.code
    }
}
