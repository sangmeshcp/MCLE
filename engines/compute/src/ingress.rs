//! HTTP to a workload: the request is sent on to one of its containers and the answer returned.

use crate::Compute;
use bytes::Bytes;
use mcle_sdk::io::Body;
use mcle_sdk::{OpInput, OpOutput, SandboxId};
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const MAX_RESPONSE: usize = 32 * 1024 * 1024;
/// How long a request waits for an instance to start and to listen.
const START_WAIT: Duration = Duration::from_secs(30);
const RESPONSE_WAIT: Duration = Duration::from_secs(300);

const HOP_BY_HOP: [&str; 9] = [
    "connection",
    "content-length",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "expect",
];

fn text(status: u16, message: &str) -> OpOutput {
    OpOutput {
        status,
        headers: Vec::new(),
        body: Body::Bytes {
            content_type: "text/plain; charset=utf-8".into(),
            data: Bytes::from(message.to_string()),
        },
    }
}

/// Keeps what may stand in a request target and encodes the rest.
fn encode(s: &str, keep: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || keep.as_bytes().contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn request(input: &OpInput, path: &str) -> Vec<u8> {
    let mut target = encode(path, "-._~!$&'()*+,;=:@/%");
    if !target.starts_with('/') {
        target.insert(0, '/');
    }
    for (n, (k, v)) in input.query.iter().enumerate() {
        target.push(if n == 0 { '?' } else { '&' });
        target.push_str(&encode(k, "-._~"));
        if !v.is_empty() {
            target.push('=');
            target.push_str(&encode(v, "-._~"));
        }
    }
    let method: String = input
        .method
        .chars()
        .filter(char::is_ascii_alphabetic)
        .collect();
    let mut head = format!("{method} {target} HTTP/1.1\r\n");
    for (k, v) in &input.headers {
        let lower = k.to_ascii_lowercase();
        let token = !k.is_empty()
            && k.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
        if !token || HOP_BY_HOP.contains(&lower.as_str()) || v.contains(['\r', '\n', '\0']) {
            continue;
        }
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        input.raw.len()
    ));
    let mut out = head.into_bytes();
    out.extend_from_slice(&input.raw);
    out
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// The body of a chunked response; `None` if it is cut short or malformed.
fn dechunk(mut rest: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let end = find(rest, b"\r\n")?;
        let size = std::str::from_utf8(rest.get(..end)?).ok()?;
        let size = usize::from_str_radix(size.split(';').next()?.trim(), 16).ok()?;
        rest = rest.get(end + 2..)?;
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(rest.get(..size)?);
        rest = rest.get(size.checked_add(2)?..)?;
    }
}

fn response(raw: &[u8], head_only: bool) -> Option<OpOutput> {
    let end = find(raw, b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(raw.get(..end)?);
    let mut lines = head.split("\r\n");
    let status: u16 = lines.next()?.split_whitespace().nth(1)?.parse().ok()?;
    let mut headers = Vec::new();
    let mut content_type = String::new();
    let (mut chunked, mut length) = (false, None);
    for line in lines {
        let (k, v) = line.split_once(':')?;
        let (lower, v) = (k.to_ascii_lowercase(), v.trim());
        match lower.as_str() {
            "content-type" => content_type = v.to_string(),
            "transfer-encoding" => chunked = v.to_ascii_lowercase().contains("chunked"),
            "content-length" => length = v.parse::<usize>().ok(),
            _ if HOP_BY_HOP.contains(&lower.as_str()) => {}
            _ => headers.push((k.to_string(), v.to_string())),
        }
    }
    let rest = raw.get(end + 4..)?;
    let data = if head_only || status == 204 || status == 304 {
        Vec::new()
    } else if chunked {
        dechunk(rest)?
    } else {
        match length {
            Some(n) => rest.get(..n)?.to_vec(),
            None => rest.to_vec(),
        }
    };
    Some(OpOutput {
        status,
        headers,
        body: Body::Bytes {
            content_type: if content_type.is_empty() {
                "application/octet-stream".into()
            } else {
                content_type
            },
            data: Bytes::from(data),
        },
    })
}

/// Sends the request to `to`. A connection that is refused is tried again for `wait`, as the
/// program in a container that has just started may not listen yet.
pub async fn forward(to: SocketAddr, input: &OpInput, path: &str, wait: Duration) -> OpOutput {
    let deadline = Instant::now() + wait;
    let mut stream = loop {
        match TcpStream::connect(to).await {
            Ok(s) => break s,
            Err(e) if Instant::now() > deadline => {
                return text(502, &format!("cannot connect to the container: {e}"))
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    };
    let sent = request(input, path);
    let head_only = input.method.eq_ignore_ascii_case("HEAD");
    let exchange = async {
        stream.write_all(&sent).await?;
        let mut raw = Vec::new();
        let mut chunk = vec![0u8; 16 * 1024];
        loop {
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                break;
            }
            raw.extend_from_slice(chunk.get(..n).unwrap_or_default());
            if raw.len() > MAX_RESPONSE {
                break;
            }
            // A server that keeps the connection open is done once the body is complete.
            if let Some(done) = complete(&raw, head_only) {
                if done {
                    break;
                }
            }
        }
        Ok::<_, std::io::Error>(raw)
    };
    match tokio::time::timeout(RESPONSE_WAIT, exchange).await {
        Ok(Ok(raw)) if raw.len() <= MAX_RESPONSE => response(&raw, head_only)
            .unwrap_or_else(|| text(502, "the container's answer is not HTTP")),
        Ok(Ok(_)) => text(502, "the container's answer is too large"),
        Ok(Err(e)) => text(502, &format!("the container closed the connection: {e}")),
        Err(_) => text(504, "the container did not answer in time"),
    }
}

/// Whether a response with a declared length is all here; `None` when only closing tells.
fn complete(raw: &[u8], head_only: bool) -> Option<bool> {
    let end = find(raw, b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(raw.get(..end)?).to_ascii_lowercase();
    if head_only {
        return Some(true);
    }
    let length = head.split("\r\n").find_map(|l| {
        l.strip_prefix("content-length:")?
            .trim()
            .parse::<usize>()
            .ok()
    })?;
    Some(raw.len() >= end + 4 + length)
}

impl Compute {
    /// Serves a request from an instance of `key`, on `port` or the ingress port.
    pub async fn serve(
        &self,
        sb: &SandboxId,
        key: &str,
        port: Option<u16>,
        input: &OpInput,
        path: &str,
    ) -> OpOutput {
        match self.upstream(sb, key, port, START_WAIT).await {
            Some(to) => forward(to, input, path, START_WAIT).await,
            None => text(503, "no instance of this service is running"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_cannot_add_lines() {
        let input = OpInput {
            method: "GET".into(),
            headers: vec![
                ("x-ok".into(), "1".into()),
                ("x-bad".into(), "a\r\nEvil: 1".into()),
                ("x bad".into(), "1".into()),
                ("Connection".into(), "keep-alive".into()),
            ],
            query: vec![("q".into(), "a b\r\n".into())],
            ..Default::default()
        };
        let out = String::from_utf8(request(&input, "/a b\r\nX: 1")).unwrap_or_default();
        assert!(out.starts_with("GET /a%20b%0D%0AX:%201?q=a%20b%0D%0A HTTP/1.1\r\nx-ok: 1\r\n"));
        assert!(
            !out.contains("Evil") && !out.contains("keep-alive"),
            "{out}"
        );
    }

    #[test]
    fn responses_are_read_by_their_framing() {
        assert_eq!(dechunk(b"3\r\nabc\r\n0\r\n\r\n"), Some(b"abc".to_vec()));
        assert_eq!(dechunk(b"ffffffffffffffff\r\nabc"), None);
        assert_eq!(dechunk(b"3\r\nab"), None);
        assert!(response(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nab", false).is_none());
        let ok = response(
            b"HTTP/1.1 201 X\r\nContent-Length: 2\r\nX-A: b\r\n\r\nab",
            false,
        );
        assert!(ok.is_some_and(|r| r.status == 201 && r.headers == [("X-A".into(), "b".into())]));
    }
}
