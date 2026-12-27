//! The parts of an upload body. IAM judges an upload on the object's name, which may only be in
//! the body, so the adapter and Cloud Storage must read it the same way.

use std::borrow::Cow;

/// Largest compressed upload accepted once decompressed.
const MAX_INFLATED: usize = 512 << 20;

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// The body with its compression removed. Google's Java client compresses multipart uploads and
/// the metadata that starts a resumable one. For a plain media upload the header describes the
/// object, so the body is kept.
pub fn decompressed<'a>(
    headers: &[(String, String)],
    resumable: bool,
    raw: &'a [u8],
) -> Result<Cow<'a, [u8]>, String> {
    let gzip =
        header(headers, "content-encoding").is_some_and(|e| e.trim().eq_ignore_ascii_case("gzip"));
    let wrapped = resumable
        || header(headers, "content-type").is_some_and(|t| t.starts_with("multipart/related"));
    if !gzip || !wrapped || raw.is_empty() {
        return Ok(Cow::Borrowed(raw));
    }
    mcle_wire_gzip::gunzip(raw, MAX_INFLATED).map(Cow::Owned)
}

pub struct Multipart<'a> {
    pub metadata: &'a [u8],
    pub media: &'a [u8],
    pub media_type: Option<String>,
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The JSON part and the media part of a `multipart/related` upload.
pub fn multipart<'a>(headers: &[(String, String)], raw: &'a [u8]) -> Option<Multipart<'a>> {
    let boundary = header(headers, "content-type")?
        .split(';')
        .find_map(|p| p.trim().strip_prefix("boundary="))?
        .trim_matches('"');
    let delim = format!("--{boundary}");
    let mut parts = Vec::new();
    let mut rest = raw;
    while let Some(i) = find(rest, delim.as_bytes()) {
        rest = &rest[i + delim.len()..];
        if rest.starts_with(b"--") {
            break;
        }
        let end = find(rest, delim.as_bytes()).unwrap_or(rest.len());
        parts.push(&rest[..end]);
    }
    let split = |p: &'a [u8]| -> (String, &'a [u8]) {
        let p = p.strip_prefix(b"\r\n").unwrap_or(p);
        let sep = find(p, b"\r\n\r\n").unwrap_or(0);
        let head = String::from_utf8_lossy(&p[..sep]).to_string();
        let body = &p[(sep + 4).min(p.len())..];
        (head, body.strip_suffix(b"\r\n").unwrap_or(body))
    };
    let (_, metadata) = split(parts.first()?);
    let (media_head, media) = split(parts.get(1)?);
    let media_type = media_head.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim()
            .eq_ignore_ascii_case("content-type")
            .then(|| v.trim().to_string())
    });
    Some(Multipart {
        metadata,
        media,
        media_type,
    })
}
