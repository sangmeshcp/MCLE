//! The gRPC wire: length-prefixed messages, compression, deadlines, headers and trailers.

use crate::status::{Code, Status};
use bytes::{Buf, Bytes, BytesMut};
use http::{HeaderMap, HeaderName, HeaderValue};
use hyper::body::{Body, Frame, SizeHint};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::mpsc;

/// The largest inbound message, before and after decompression.
pub const MAX_MESSAGE: usize = 20 * 1024 * 1024;

/// How a request's compressed messages were encoded (`grpc-encoding`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Identity,
    Gzip,
}

impl Encoding {
    pub fn from_header(value: Option<&str>) -> Result<Encoding, Status> {
        match value {
            None | Some("identity") => Ok(Encoding::Identity),
            Some("gzip") => Ok(Encoding::Gzip),
            Some(other) => Err(Status::new(
                Code::Unimplemented,
                format!("grpc-encoding `{other}` is not supported; use identity or gzip"),
            )),
        }
    }
}

/// Reads the messages of a request stream, buffering no more than one of them.
pub struct MessageReader<B> {
    body: B,
    buf: BytesMut,
    encoding: Encoding,
    trailers: Option<HeaderMap>,
}

impl<B> MessageReader<B>
where
    B: Body<Data = Bytes> + Unpin,
    B::Error: std::fmt::Display,
{
    pub fn new(body: B, encoding: Encoding) -> Self {
        MessageReader {
            body,
            buf: BytesMut::new(),
            encoding,
            trailers: None,
        }
    }

    /// The trailers, once the body has ended with them: a server's status.
    pub fn trailers(&self) -> Option<&HeaderMap> {
        self.trailers.as_ref()
    }

    /// The next message, or `None` when the client has finished sending. Cancel-safe: a partly
    /// received message stays buffered.
    pub async fn next(&mut self) -> Result<Option<Bytes>, Status> {
        loop {
            if let Some(m) = self.take()? {
                return Ok(Some(m));
            }
            let frame = std::future::poll_fn(|cx| Pin::new(&mut self.body).poll_frame(cx)).await;
            match frame {
                Some(Ok(f)) => match f.into_data() {
                    Ok(data) => self.buf.extend_from_slice(&data),
                    Err(f) => self.trailers = f.into_trailers().ok().or(self.trailers.take()),
                },
                Some(Err(e)) => return Err(Status::new(Code::Cancelled, e.to_string())),
                None if self.buf.is_empty() => return Ok(None),
                None => return Err(Status::new(Code::Internal, "truncated gRPC message")),
            }
        }
    }

    fn take(&mut self) -> Result<Option<Bytes>, Status> {
        if self.buf.len() < 5 {
            return Ok(None);
        }
        let compressed = self.buf[0];
        let len = u32::from_be_bytes([self.buf[1], self.buf[2], self.buf[3], self.buf[4]]) as usize;
        if len > MAX_MESSAGE {
            return Err(Status::new(
                Code::ResourceExhausted,
                format!("received message of {len} bytes; the limit is {MAX_MESSAGE}"),
            ));
        }
        if self.buf.len() < 5 + len {
            return Ok(None);
        }
        self.buf.advance(5);
        let data = self.buf.split_to(len).freeze();
        match (compressed, self.encoding) {
            (0, _) => Ok(Some(data)),
            (1, Encoding::Gzip) => mcle_wire_gzip::gunzip(&data, MAX_MESSAGE)
                .map(|d| Some(Bytes::from(d)))
                .map_err(|e| Status::new(Code::Internal, format!("invalid gzip message: {e}"))),
            _ => Err(Status::new(Code::Internal, "invalid gRPC message flag")),
        }
    }
}

/// An uncompressed message with its five-byte prefix.
pub fn framed(message: &[u8]) -> Bytes {
    let mut out = Vec::with_capacity(message.len() + 5);
    out.push(0);
    out.extend_from_slice(
        &u32::try_from(message.len())
            .unwrap_or(u32::MAX)
            .to_be_bytes(),
    );
    out.extend_from_slice(message);
    out.into()
}

/// `grpc-timeout`: at most eight digits and a unit.
pub fn parse_timeout(value: &str) -> Option<Duration> {
    let split = value.len().checked_sub(1)?;
    let (digits, unit) = (value.get(..split)?, value.get(split..)?);
    if digits.is_empty() || digits.len() > 8 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u64 = digits.parse().ok()?;
    Some(match unit {
        "H" => Duration::from_secs(n * 3600),
        "M" => Duration::from_secs(n * 60),
        "S" => Duration::from_secs(n),
        "m" => Duration::from_millis(n),
        "u" => Duration::from_micros(n),
        "n" => Duration::from_nanos(n),
        _ => return None,
    })
}

fn header(map: &mut HeaderMap, name: &'static str, value: &str) {
    if let Ok(v) = HeaderValue::from_str(value) {
        map.insert(HeaderName::from_static(name), v);
    }
}

/// `details` is the serialized `google.rpc.Status`, sent only when there are details.
pub(crate) fn status_headers(status: &Status, details: Option<&[u8]>) -> HeaderMap {
    use base64::Engine as _;
    let mut map = HeaderMap::new();
    header(&mut map, "grpc-status", &(status.code as u8).to_string());
    if !status.message.is_empty() {
        header(&mut map, "grpc-message", &status.encoded_message());
    }
    if let Some(d) = details {
        let encoded = base64::engine::general_purpose::STANDARD_NO_PAD.encode(d);
        header(&mut map, "grpc-status-details-bin", &encoded);
    }
    map
}

/// A response body: messages followed by the status trailers.
pub enum GrpcBody {
    /// The whole response is known; with neither part it is a trailers-only response.
    Ready {
        data: Option<Bytes>,
        trailers: Option<HeaderMap>,
    },
    /// Frames produced by a streaming call. The bounded channel is the backpressure: the
    /// producer waits until h2 flow control lets the connection take more.
    Stream(mpsc::Receiver<Frame<Bytes>>),
}

impl GrpcBody {
    /// Messages known up front and an `OK` status.
    pub fn messages(messages: &[Vec<u8>]) -> Self {
        let mut data = BytesMut::new();
        for m in messages {
            data.extend_from_slice(&framed(m));
        }
        GrpcBody::Ready {
            data: (!data.is_empty()).then(|| data.freeze()),
            trailers: Some(status_headers(&Status::new(Code::Ok, ""), None)),
        }
    }

    /// No body: the status belongs in the response headers.
    pub fn empty() -> Self {
        GrpcBody::Ready {
            data: None,
            trailers: None,
        }
    }

    pub fn message_frame(message: &[u8]) -> Frame<Bytes> {
        Frame::data(framed(message))
    }
}

impl Body for GrpcBody {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        match &mut *self {
            GrpcBody::Ready { data, trailers } => Poll::Ready(
                data.take()
                    .map(Frame::data)
                    .or_else(|| trailers.take().map(Frame::trailers))
                    .map(Ok),
            ),
            GrpcBody::Stream(rx) => rx.poll_recv(cx).map(|f| f.map(Ok)),
        }
    }

    fn is_end_stream(&self) -> bool {
        matches!(
            self,
            GrpcBody::Ready {
                data: None,
                trailers: None
            }
        )
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::default()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct Chunks(VecDeque<Bytes>);

    impl Body for Chunks {
        type Data = Bytes;
        type Error = String;
        fn poll_frame(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, String>>> {
            Poll::Ready(self.0.pop_front().map(|c| Ok(Frame::data(c))))
        }
    }

    fn reader(chunks: &[&[u8]], encoding: Encoding) -> MessageReader<Chunks> {
        let chunks = chunks.iter().map(|c| Bytes::copy_from_slice(c)).collect();
        MessageReader::new(Chunks(chunks), encoding)
    }

    #[tokio::test]
    async fn messages_span_chunks() {
        let mut r = reader(
            &[&[0, 0, 0], &[0, 2, b'h'], b"i\0\0\0\0\0"],
            Encoding::Identity,
        );
        assert_eq!(r.next().await.unwrap().unwrap(), "hi");
        assert_eq!(r.next().await.unwrap().unwrap(), "");
        assert_eq!(r.next().await.unwrap(), None);
    }

    #[tokio::test]
    async fn malformed_frames_are_errors() {
        for (bytes, code) in [
            (&[0u8, 0, 0, 0, 9, 1][..], Code::Internal),
            (&[0, 0, 0][..], Code::Internal),
            (&[0, 0xff, 0xff, 0xff, 0xff][..], Code::ResourceExhausted),
            (&[1, 0, 0, 0, 1, 0][..], Code::Internal),
            (&[7, 0, 0, 0, 0][..], Code::Internal),
        ] {
            let got = reader(&[bytes], Encoding::Identity).next().await;
            assert_eq!(got.unwrap_err().code, code, "{bytes:?}");
        }
        let bad = reader(&[&[1, 0, 0, 0, 2, 1, 2]], Encoding::Gzip)
            .next()
            .await;
        assert_eq!(bad.unwrap_err().code, Code::Internal);
        assert!(Encoding::from_header(Some("br")).is_err());
    }

    #[test]
    fn timeouts() {
        assert_eq!(parse_timeout("250m"), Some(Duration::from_millis(250)));
        assert_eq!(parse_timeout("2H"), Some(Duration::from_secs(7200)));
        for bad in ["", "S", "1x", "123456789S", "-1S", "é"] {
            assert_eq!(parse_timeout(bad), None, "{bad}");
        }
    }
}
