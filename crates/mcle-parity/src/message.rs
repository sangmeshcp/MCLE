//! Raw HTTP/1.1 as it crossed the proxy.

use crate::codec::{split_target, Message};

/// One call: what was sent to which host, and what came back.
#[derive(Clone, Debug, Default)]
pub struct Exchange {
    pub host: String,
    pub at_ms: u64,
    pub request: Message,
    pub response: Message,
}

/// Bodies beyond this are not recorded.
pub const MAX_BODY: usize = 1024 * 1024;
const MAX_HEAD: usize = 64 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    /// More bytes are needed.
    Partial,
    /// The stream cannot be followed any further.
    Lost,
}

type Head = (String, Vec<(String, String)>, usize);

fn head(buf: &[u8]) -> Result<Head, Parsed> {
    let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err(match buf.len() > MAX_HEAD {
            true => Parsed::Lost,
            false => Parsed::Partial,
        });
    };
    let text = String::from_utf8_lossy(&buf[..end]);
    let mut lines = text.split("\r\n");
    let start = lines.next().unwrap_or_default().to_string();
    let headers = lines
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            Some((k.trim().to_ascii_lowercase(), v.trim().to_string()))
        })
        .collect();
    Ok((start, headers, end + 4))
}

/// The body after a head, and the bytes it took.
fn body(
    headers: &[(String, String)],
    rest: &[u8],
    until_close: bool,
    closed: bool,
) -> Result<(Vec<u8>, usize), Parsed> {
    let value = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    if value("transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked")) {
        return chunked(rest);
    }
    if let Some(n) = value("content-length") {
        let n: usize = n.parse().map_err(|_| Parsed::Lost)?;
        if n > MAX_BODY {
            return Err(Parsed::Lost);
        }
        return match rest.get(..n) {
            Some(b) => Ok((b.to_vec(), n)),
            None => Err(Parsed::Partial),
        };
    }
    if until_close {
        return match closed {
            true => Ok((rest.to_vec(), rest.len())),
            false if rest.len() > MAX_BODY => Err(Parsed::Lost),
            false => Err(Parsed::Partial),
        };
    }
    Ok((Vec::new(), 0))
}

fn chunked(rest: &[u8]) -> Result<(Vec<u8>, usize), Parsed> {
    let mut out = Vec::new();
    let mut at = 0;
    loop {
        let line = rest[at..]
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or(Parsed::Partial)?;
        let size = std::str::from_utf8(&rest[at..at + line]).map_err(|_| Parsed::Lost)?;
        let size = size.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size, 16).map_err(|_| Parsed::Lost)?;
        at += line + 2;
        if size == 0 {
            // Trailers end with an empty line.
            loop {
                let line = rest[at..]
                    .windows(2)
                    .position(|w| w == b"\r\n")
                    .ok_or(Parsed::Partial)?;
                at += line + 2;
                if line == 0 {
                    return Ok((out, at));
                }
            }
        }
        if size > MAX_BODY || out.len() + size > MAX_BODY {
            return Err(Parsed::Lost);
        }
        let data = rest.get(at..at + size + 2).ok_or(Parsed::Partial)?;
        out.extend_from_slice(&data[..size]);
        at += size + 2;
    }
}

/// Undoes the codings a body may still carry.
/// `None` if they cannot be undone.
fn decode(headers: &mut Vec<(String, String)>, mut body: Vec<u8>) -> Option<Vec<u8>> {
    if mcle_s3::chunked::is_chunked(headers) {
        body = mcle_s3::chunked::decode(&body)?;
        // The framing is gone, so the header that announced it goes too.
        for (name, value) in headers.iter_mut() {
            if name == "content-encoding" {
                let rest: Vec<&str> = value
                    .split(',')
                    .map(str::trim)
                    .filter(|v| *v != "aws-chunked")
                    .collect();
                *value = rest.join(",");
            }
        }
        headers.retain(|(name, value)| name != "content-encoding" || !value.is_empty());
    }
    let gzip = headers
        .iter()
        .any(|(k, v)| k == "content-encoding" && v.contains("gzip"));
    if gzip && !body.is_empty() {
        body = mcle_wire_gzip::gunzip(&body, MAX_BODY).ok()?;
    }
    Some(body)
}

/// The next request in `buf`, and how many bytes it took.
pub fn request(buf: &[u8]) -> Result<(Message, usize), Parsed> {
    let (start, headers, used) = head(buf)?;
    let mut words = start.split(' ');
    let (method, target) = match (words.next(), words.next()) {
        (Some(m), Some(t)) if t.starts_with('/') => (m.to_string(), t),
        _ => return Err(Parsed::Lost),
    };
    let (path, query) = split_target(target);
    let (raw, taken) = body(&headers, &buf[used..], false, false)?;
    let mut headers = headers;
    let body = decode(&mut headers, raw);
    let message = Message {
        method,
        path,
        query,
        status: 0,
        unreadable: body.is_none(),
        body: body.unwrap_or_default(),
        headers,
    };
    Ok((message, used + taken))
}

/// The next response in `buf`. `closed` says the server has ended the stream, which ends a
/// response without a length.
pub fn response(buf: &[u8], method: &str, closed: bool) -> Result<(Message, usize), Parsed> {
    read_response(buf, method, closed).map_err(|e| match closed {
        true => Parsed::Lost,
        false => e,
    })
}

fn read_response(buf: &[u8], method: &str, closed: bool) -> Result<(Message, usize), Parsed> {
    let (start, headers, used) = head(buf)?;
    let status: u16 = start
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or(Parsed::Lost)?;
    if status == 101 {
        return Err(Parsed::Lost);
    }
    let bodiless = method == "HEAD" || status < 200 || status == 204 || status == 304;
    let (raw, taken) = match bodiless {
        true => (Vec::new(), 0),
        false => body(&headers, &buf[used..], true, closed)?,
    };
    let mut headers = headers;
    let body = decode(&mut headers, raw);
    let message = Message {
        status,
        unreadable: body.is_none(),
        body: body.unwrap_or_default(),
        headers,
        ..Message::default()
    };
    Ok((message, used + taken))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn follows_lengths_and_chunks() {
        let two = b"POST /a?b=1 HTTP/1.1\r\nContent-Length: 2\r\n\r\nhiGET / HTTP/1.1\r\n\r\n";
        let (first, used) = request(two).unwrap();
        assert_eq!((first.method.as_str(), first.path.as_str()), ("POST", "/a"));
        assert_eq!(first.body, b"hi");
        assert_eq!(request(&two[used..]).unwrap().0.method, "GET");
        assert_eq!(request(&two[..20]).unwrap_err(), Parsed::Partial);

        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n";
        let (r, used) = response(chunked, "GET", false).unwrap();
        assert_eq!(
            (r.body.as_slice(), used),
            (b"abc".as_slice(), chunked.len())
        );
        for cut in [30, chunked.len() - 2] {
            assert_eq!(
                response(&chunked[..cut], "GET", false).unwrap_err(),
                Parsed::Partial
            );
            assert_eq!(
                response(&chunked[..cut], "GET", true).unwrap_err(),
                Parsed::Lost
            );
        }
        let bad = b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 2\r\n\r\nhi";
        let (r, used) = response(bad, "GET", false).unwrap();
        assert!(r.unreadable && r.body.is_empty() && used == bad.len());
        let head = b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n";
        assert_eq!(response(head, "HEAD", false).unwrap().1, head.len());
    }
}
