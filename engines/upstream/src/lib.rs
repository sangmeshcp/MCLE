#![forbid(unsafe_code)]
//! Calls MCLE makes to a server that speaks the wire protocol itself, such as an emulator in a
//! sidecar: gRPC over cleartext HTTP/2, with messages given and returned as proto3 JSON, and
//! plain HTTP/1.1. Responses are read only as fast as the caller takes them, and dropping a
//! response cancels the call.

use bytes::Bytes;
use http::{HeaderMap, Request};
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::body::Incoming;
use hyper::client::conn::{http1, http2};
use hyper_util::rt::{TokioExecutor, TokioIo};
use mcle_grpc::{Api, Code, Encoding, MessageReader, Status};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, GrpcDescriptors};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;
use tokio::net::TcpStream;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The error key under which the `google.rpc` details of a server's status are kept.
pub const DETAILS: &str = "googleRpc";

fn unreachable_server(host: &str, port: u16, why: impl std::fmt::Display) -> CloudError {
    CloudError::new(
        ErrorKind::Internal,
        format!("MCLE: the server at {host}:{port} is unreachable: {why}"),
    )
    .with_code(Code::Unavailable.name())
    .with_status(503)
}

/// A server's status as the error MCLE answers with, keeping its canonical name and details.
fn error_of(status: Status) -> CloudError {
    let (kind, http) = match status.code {
        Code::InvalidArgument | Code::FailedPrecondition | Code::OutOfRange => {
            (ErrorKind::InvalidArgument, 400)
        }
        Code::Unauthenticated => (ErrorKind::Unauthenticated, 401),
        Code::PermissionDenied => (ErrorKind::AccessDenied, 403),
        Code::NotFound => (ErrorKind::NotFound, 404),
        Code::AlreadyExists => (ErrorKind::AlreadyExists, 409),
        Code::Aborted => (ErrorKind::Conflict, 409),
        Code::ResourceExhausted => (ErrorKind::Throttled, 429),
        Code::Unimplemented => (ErrorKind::NotImplemented, 501),
        Code::Unavailable => (ErrorKind::Internal, 503),
        Code::DeadlineExceeded => (ErrorKind::Internal, 504),
        _ => (ErrorKind::Internal, 500),
    };
    let mut error = CloudError::new(kind, status.message)
        .with_code(status.code.name())
        .with_status(http);
    if !status.details.is_empty() {
        error = error.with_details(serde_json::json!({ DETAILS: status.details }));
    }
    error
}

/// The error of a `google.rpc.Status` received as data, such as a long-running operation's.
pub fn status_error(code: i64, message: &str) -> CloudError {
    let code = u8::try_from(code).ok().and_then(Code::from_number);
    error_of(Status::new(code.unwrap_or(Code::Unknown), message))
}

/// Waits between looks at an operation that a server has not finished.
pub async fn sleep(d: Duration) {
    tokio::time::sleep(d).await;
}

/// Replaces `from` at the start of every string in `value` that is `from` or continues it with
/// `/`. Maps resource names between what a client calls them and what the server does.
pub fn rename(value: &mut Value, from: &str, to: &str) {
    let mut stack = vec![value];
    while let Some(v) = stack.pop() {
        match v {
            Value::String(s) => {
                if let Some(rest) = s.strip_prefix(from) {
                    if rest.is_empty() || rest.starts_with('/') {
                        *s = format!("{to}{rest}");
                    }
                }
            }
            Value::Array(items) => stack.extend(items),
            Value::Object(map) => stack.extend(map.values_mut()),
            _ => {}
        }
    }
}

type Sender = http2::SendRequest<Full<Bytes>>;

/// A gRPC client for the methods of one descriptor set.
pub struct Grpc {
    api: Api,
    /// One connection per server, shared by its calls.
    connections: Mutex<HashMap<(String, u16), Sender>>,
}

impl Grpc {
    pub fn new(descriptors: &GrpcDescriptors) -> Result<Grpc, String> {
        Ok(Grpc {
            api: Api::load(descriptors)?,
            connections: Mutex::default(),
        })
    }

    async fn sender(&self, host: &str, port: u16) -> Result<Sender, CloudError> {
        let key = (host.to_string(), port);
        let cached = self
            .connections
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&key)
            .cloned();
        if let Some(mut sender) = cached {
            if sender.ready().await.is_ok() {
                return Ok(sender);
            }
        }
        let lost = |e: String| unreachable_server(host, port, e);
        let connect = async {
            let stream = TcpStream::connect((host, port))
                .await
                .map_err(|e| lost(e.to_string()))?;
            let _ = stream.set_nodelay(true);
            http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
                .await
                .map_err(|e| lost(e.to_string()))
        };
        let (sender, connection) = tokio::time::timeout(CONNECT_TIMEOUT, connect)
            .await
            .map_err(|_| lost("timed out".into()))??;
        tokio::spawn(connection);
        self.connections
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key, sender.clone());
        Ok(sender)
    }

    /// Calls `method` (`package.Service/Method`) with one request message.
    pub async fn call(
        &self,
        (host, port): (&str, u16),
        method: &str,
        request: Value,
    ) -> Result<Replies<'_>, CloudError> {
        let desc = self.api.method(method).ok_or_else(|| {
            CloudError::new(
                ErrorKind::NotImplemented,
                format!("MCLE has no descriptor for {method}"),
            )
        })?;
        let message = desc.encode_request(request).map_err(error_of)?;
        let http_request = Request::builder()
            .method("POST")
            .uri(format!("http://{host}:{port}/{method}"))
            .header("content-type", "application/grpc")
            .header("te", "trailers")
            .body(Full::new(mcle_grpc::framed(&message)))
            .map_err(|e| CloudError::internal(e.to_string()))?;
        let mut sender = self.sender(host, port).await?;
        let response = sender
            .send_request(http_request)
            .await
            .map_err(|e| unreachable_server(host, port, e))?;
        if response.status() != http::StatusCode::OK {
            return Err(unreachable_server(host, port, response.status()));
        }
        let (parts, body) = response.into_parts();
        Ok(Replies {
            api: &self.api,
            method: desc,
            reader: MessageReader::new(body, Encoding::Identity),
            head: parts.headers,
        })
    }

    /// A call that answers exactly one message.
    pub async fn unary(
        &self,
        server: (&str, u16),
        method: &str,
        request: Value,
    ) -> Result<Value, CloudError> {
        let mut replies = self.call(server, method, request).await?;
        let first = replies.next().await?;
        match (first, replies.next().await?) {
            (Some(m), None) => Ok(m),
            _ => Err(CloudError::internal(format!(
                "{method} did not answer one message"
            ))),
        }
    }
}

/// The messages of one call.
pub struct Replies<'a> {
    api: &'a Api,
    method: &'a mcle_grpc::Method,
    reader: MessageReader<Incoming>,
    head: HeaderMap,
}

impl Replies<'_> {
    /// The next message; `None` once the server has finished with status `OK`.
    pub async fn next(&mut self) -> Result<Option<Value>, CloudError> {
        if let Some(message) = self.reader.next().await.map_err(error_of)? {
            return self
                .method
                .decode_response(message)
                .map(Some)
                .map_err(error_of);
        }
        // The status is in the trailers, or in the headers of a trailers-only response.
        let found = self
            .reader
            .trailers()
            .and_then(Status::from_wire)
            .or_else(|| Status::from_wire(&self.head));
        match found {
            Some((status, _)) if status.code == Code::Ok => Ok(None),
            Some((mut status, details)) => {
                if let Some(d) = details {
                    status.details = self.api.decode_details(&d);
                }
                Err(error_of(status))
            }
            None => Err(error_of(Status::new(
                Code::Unavailable,
                "MCLE: the server ended the call without a status",
            ))),
        }
    }
}

/// One HTTP/1.1 request, the response body read up to `limit` bytes.
pub async fn http(
    server: (&str, u16),
    method: &str,
    target: &str,
    body: Bytes,
    limit: usize,
) -> Result<(u16, Bytes), CloudError> {
    let headers = [("content-type".to_string(), "application/json".to_string())];
    let (status, _, bytes) = forward(server, method, target, &headers, body, limit).await?;
    Ok((status, bytes))
}

/// [`http`] with the request's headers given and the response's returned.
pub async fn forward(
    (host, port): (&str, u16),
    method: &str,
    target: &str,
    headers: &[(String, String)],
    body: Bytes,
    limit: usize,
) -> Result<(u16, HeaderMap, Bytes), CloudError> {
    let lost = |e: String| unreachable_server(host, port, e);
    let stream = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host, port)))
        .await
        .map_err(|_| lost("timed out".into()))?
        .map_err(|e| lost(e.to_string()))?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|e| lost(e.to_string()))?;
    tokio::spawn(connection);
    let mut request = Request::builder()
        .method(method)
        .uri(target)
        .header("host", format!("{host}:{port}"));
    for (name, value) in headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let request = request
        .body(Full::new(body))
        // The message is fixed: a header value may be a credential.
        .map_err(|_| lost("the request could not be written".into()))?;
    let response = sender
        .send_request(request)
        .await
        .map_err(|e| lost(e.to_string()))?;
    let (parts, body) = response.into_parts();
    let bytes = Limited::new(body, limit)
        .collect()
        .await
        .map_err(|e| lost(e.to_string()))?
        .to_bytes();
    Ok((parts.status.as_u16(), parts.headers, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn names_are_renamed_only_as_whole_prefixes() {
        let mut v = json!({"a": "p/i/x", "b": ["p/i", "p/ix", "x p/i"], "c": {"d": 1}});
        rename(&mut v, "p/i", "q/j");
        assert_eq!(
            v,
            json!({"a": "q/j/x", "b": ["q/j", "p/ix", "x p/i"], "c": {"d": 1}})
        );
    }

    #[test]
    fn deep_values_do_not_overflow() {
        let mut deep = json!("p/i");
        for _ in 0..30_000 {
            deep = Value::Array(vec![deep]);
        }
        rename(&mut deep, "p/i", "q/j");
        // Dropping it would recurse.
        std::mem::forget(deep);
    }
}
