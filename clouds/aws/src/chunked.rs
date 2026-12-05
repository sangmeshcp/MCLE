//! `aws-chunked` request bodies: `<hex size>[;chunk-signature=…]\r\n<data>\r\n` repeated, ending
//! with a zero-size chunk and optional trailing headers such as `x-amz-checksum-sha256`.

/// Whether the body is framed as `aws-chunked` (SigV4 streaming payloads).
pub fn is_chunked(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(k, v)| {
        (k.eq_ignore_ascii_case("content-encoding") && v.contains("aws-chunked"))
            || (k.eq_ignore_ascii_case("x-amz-content-sha256") && v.starts_with("STREAMING-"))
    })
}

/// The payload of an `aws-chunked` body, or `None` when the framing is malformed.
pub fn decode(raw: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(raw.len());
    let mut rest = raw;
    loop {
        let eol = rest.windows(2).position(|w| w == b"\r\n")?;
        let line = std::str::from_utf8(&rest[..eol]).ok()?;
        let size = usize::from_str_radix(line.split(';').next()?.trim(), 16).ok()?;
        rest = &rest[eol + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(rest.get(..size)?);
        rest = rest.get(size..)?;
        rest = rest.strip_prefix(b"\r\n").unwrap_or(rest);
    }
}

/// `Content-Encoding` without the `aws-chunked` transfer coding, if anything remains.
pub fn content_encoding(value: &str) -> Option<String> {
    let rest: Vec<&str> = value
        .split(',')
        .map(str::trim)
        .filter(|c| !c.is_empty() && !c.eq_ignore_ascii_case("aws-chunked"))
        .collect();
    (!rest.is_empty()).then(|| rest.join(","))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn decodes_signed_and_trailer_chunks() {
        let body = b"5;chunk-signature=abc\r\nhello\r\n6\r\n world\r\n0\r\nx-amz-checksum-sha256:xyz\r\n\r\n";
        assert_eq!(decode(body).unwrap(), b"hello world");
        assert_eq!(decode(b"0\r\n\r\n").unwrap(), b"");
        assert_eq!(decode(b"zz\r\n"), None);
        assert_eq!(decode(b"5\r\nhi"), None);
    }

    #[test]
    fn strips_transfer_coding() {
        assert_eq!(content_encoding("aws-chunked"), None);
        assert_eq!(
            content_encoding("aws-chunked,gzip").as_deref(),
            Some("gzip")
        );
        assert_eq!(content_encoding("gzip").as_deref(), Some("gzip"));
    }
}
