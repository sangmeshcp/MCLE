//! A defensive MIME reader for raw submissions. Every dimension of the input is bounded and
//! nothing in it is followed: parts are only decoded and stored.

use crate::address::split_list;
use crate::{Attachment, MailError};
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use base64::engine::{DecodePaddingMode, Engine as _};

const MAX_DEPTH: usize = 8;
const MAX_PARTS: usize = 100;
const MAX_HEADERS: usize = 200;
const MAX_HEADER_BYTES: usize = 64 * 1024;

const LENIENT: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true),
);

/// What a message says about itself.
#[derive(Debug, Default, PartialEq)]
pub struct Parsed {
    /// Top-level headers, unfolded, as written.
    pub headers: Vec<(String, String)>,
    pub from: Option<String>,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub reply_to: Vec<String>,
    pub subject: Option<String>,
    pub text: Option<String>,
    pub html: Option<String>,
    pub attachments: Vec<Attachment>,
}

impl Parsed {
    pub fn header(&self, name: &str) -> Option<&str> {
        header(&self.headers, name)
    }
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn invalid(m: impl Into<String>) -> MailError {
    MailError::Invalid(m.into())
}

/// The line starting at `at` without its ending, and where the next one starts.
fn line(data: &[u8], at: usize) -> (&[u8], usize) {
    let end = data[at..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(data.len(), |i| at + i);
    let text = &data[at..end];
    (
        text.strip_suffix(b"\r").unwrap_or(text),
        (end + 1).min(data.len()),
    )
}

type Headers = Vec<(String, String)>;

fn split_entity(data: &[u8]) -> Result<(Headers, &[u8]), MailError> {
    let mut headers: Headers = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let (l, next) = line(data, at);
        if next > MAX_HEADER_BYTES {
            return Err(invalid("the header section is too large"));
        }
        at = next;
        if l.is_empty() {
            break;
        }
        if l.iter().any(|&b| b == 0 || b == b'\r') {
            return Err(invalid("a header contains a bare CR or NUL"));
        }
        let text = String::from_utf8_lossy(l);
        if l[0] == b' ' || l[0] == b'\t' {
            let Some(last) = headers.last_mut() else {
                return Err(invalid("the message starts with a continuation line"));
            };
            last.1.push(' ');
            last.1.push_str(text.trim());
            continue;
        }
        let Some((name, value)) = text.split_once(':') else {
            return Err(invalid("a header line has no colon"));
        };
        crate::address::check_header_name(name.trim_end())?;
        if headers.len() == MAX_HEADERS {
            return Err(invalid("too many headers"));
        }
        headers.push((name.trim_end().to_string(), value.trim().to_string()));
    }
    Ok((headers, &data[at..]))
}

/// A structured header such as `text/plain; charset="utf-8"`: the value and its parameters.
fn params(value: &str) -> (String, Vec<(String, String)>) {
    let mut pieces = Vec::new();
    let (mut quoted, mut escaped) = (false, false);
    let mut current = String::new();
    for c in value.chars() {
        if escaped {
            escaped = false;
            current.push(c);
            continue;
        }
        match c {
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ';' if !quoted => pieces.push(std::mem::take(&mut current)),
            _ => current.push(c),
        }
    }
    pieces.push(current);
    let mut it = pieces.into_iter();
    let head = it.next().unwrap_or_default().trim().to_ascii_lowercase();
    let rest = it
        .filter_map(|p| {
            let (k, v) = p.split_once('=')?;
            let mut k = k.trim().to_ascii_lowercase();
            let mut v = v.trim().to_string();
            // RFC 2231: `filename*=utf-8''caf%C3%A9.txt`.
            if let Some(stripped) = k.strip_suffix('*') {
                k = stripped.to_string();
                let encoded = v.splitn(3, '\'').nth(2).unwrap_or(&v).to_string();
                v = mcle_sdk::util::percent_decode(&encoded);
            }
            Some((k, v))
        })
        .collect();
    (head, rest)
}

fn param<'a>(params: &'a [(String, String)], name: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

pub fn decode_base64(data: &[u8]) -> Result<Vec<u8>, MailError> {
    let compact: Vec<u8> = data
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    LENIENT
        .decode(compact)
        .map_err(|_| invalid("malformed base64 content"))
}

fn hex(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|d| d as u8)
}

/// Quoted-printable. `header` selects the RFC 2047 variant, where `_` is a space.
fn decode_quoted(data: &[u8], header: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        match data[i] {
            b'=' => {
                let pair = (
                    data.get(i + 1).copied().and_then(hex),
                    data.get(i + 2).copied().and_then(hex),
                );
                if let (Some(h), Some(l)) = pair {
                    out.push(h * 16 + l);
                    i += 3;
                    continue;
                }
                // A soft line break.
                if data[i + 1..].starts_with(b"\r\n") {
                    i += 3;
                    continue;
                }
                if data.get(i + 1) == Some(&b'\n') {
                    i += 2;
                    continue;
                }
                out.push(b'=');
            }
            b'_' if header => out.push(b' '),
            b => out.push(b),
        }
        i += 1;
    }
    out
}

/// Text in the charsets mail commonly uses; anything else is read as UTF-8 with replacements.
fn text_of(data: &[u8], charset: &str) -> String {
    match charset.to_ascii_lowercase().as_str() {
        "iso-8859-1" | "latin1" | "windows-1252" => data.iter().map(|&b| char::from(b)).collect(),
        _ => String::from_utf8_lossy(data).into_owned(),
    }
}

/// RFC 2047 encoded words (`=?utf-8?B?...?=`) in a header value.
pub fn decode_words(value: &str) -> String {
    let mut out = String::new();
    let mut rest = value;
    let mut after_word = false;
    while let Some(start) = rest.find("=?") {
        let word = &rest[start + 2..];
        let decoded = (|| {
            let (charset, word) = word.split_once('?')?;
            let (encoding, word) = word.split_once('?')?;
            let (text, tail) = word.split_once("?=")?;
            let bytes = match encoding {
                "B" | "b" => decode_base64(text.as_bytes()).ok()?,
                "Q" | "q" => decode_quoted(text.as_bytes(), true),
                _ => return None,
            };
            let charset = charset.split('*').next().unwrap_or(charset);
            Some((text_of(&bytes, charset), tail))
        })();
        let between = &rest[..start];
        match decoded {
            Some((text, tail)) => {
                // Whitespace between two encoded words is not part of the text.
                if !(after_word && between.trim().is_empty()) {
                    out.push_str(between);
                }
                out.push_str(&text);
                rest = tail;
                after_word = true;
            }
            None => {
                out.push_str(between);
                out.push_str("=?");
                rest = word;
                after_word = false;
            }
        }
    }
    out.push_str(rest);
    out
}

fn parts<'a>(body: &'a [u8], boundary: &str) -> Result<Vec<&'a [u8]>, MailError> {
    let delimiter = format!("--{boundary}").into_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    let mut open: Option<usize> = None;
    while at < body.len() {
        let (l, next) = line(body, at);
        if let Some(rest) = l.strip_prefix(delimiter.as_slice()) {
            let closing = rest.starts_with(b"--");
            if closing || rest.iter().all(u8::is_ascii_whitespace) {
                if let Some(from) = open.take() {
                    // The line ending before a delimiter belongs to the delimiter.
                    let part = &body[from..at];
                    let part = part.strip_suffix(b"\n").unwrap_or(part);
                    out.push(part.strip_suffix(b"\r").unwrap_or(part));
                    if out.len() > MAX_PARTS {
                        return Err(invalid("too many MIME parts"));
                    }
                }
                if closing {
                    return Ok(out);
                }
                open = Some(next);
            }
        }
        at = next;
    }
    Err(invalid("a multipart body has no closing boundary"))
}

fn walk(
    headers: &[(String, String)],
    body: &[u8],
    depth: usize,
    count: &mut usize,
    out: &mut Parsed,
) -> Result<(), MailError> {
    *count += 1;
    if depth > MAX_DEPTH {
        return Err(invalid("MIME parts are nested too deeply"));
    }
    if *count > MAX_PARTS {
        return Err(invalid("too many MIME parts"));
    }
    let (kind, type_params) = params(header(headers, "content-type").unwrap_or("text/plain"));
    if kind.starts_with("multipart/") {
        let boundary = param(&type_params, "boundary")
            .filter(|b| !b.is_empty() && b.len() <= 200)
            .ok_or_else(|| invalid("a multipart type has no usable boundary"))?;
        for part in parts(body, boundary)? {
            let (headers, body) = split_entity(part)?;
            walk(&headers, body, depth + 1, count, out)?;
        }
        return Ok(());
    }
    let encoding = header(headers, "content-transfer-encoding")
        .unwrap_or("7bit")
        .trim()
        .to_ascii_lowercase();
    let content = match encoding.as_str() {
        "base64" => decode_base64(body)?,
        "quoted-printable" => decode_quoted(body, false),
        "7bit" | "8bit" | "binary" | "" => body.to_vec(),
        other => {
            return Err(invalid(format!(
                "unsupported Content-Transfer-Encoding `{other}`"
            )))
        }
    };
    let (disposition, disposition_params) =
        params(header(headers, "content-disposition").unwrap_or(""));
    let filename = param(&disposition_params, "filename")
        .or_else(|| param(&type_params, "name"))
        .map(decode_words);
    let is_body = disposition != "attachment" && filename.is_none();
    let charset = param(&type_params, "charset").unwrap_or("utf-8");
    if is_body && kind == "text/plain" && out.text.is_none() {
        out.text = Some(text_of(&content, charset));
    } else if is_body && kind == "text/html" && out.html.is_none() {
        out.html = Some(text_of(&content, charset));
    } else {
        out.attachments.push(Attachment {
            filename,
            content_type: kind,
            content,
        });
    }
    Ok(())
}

/// Reads a message of at most `limit` bytes.
pub fn parse(raw: &[u8], limit: usize) -> Result<Parsed, MailError> {
    if raw.len() > limit {
        return Err(MailError::TooLarge { limit });
    }
    if raw.is_empty() {
        return Err(invalid("the message is empty"));
    }
    let (headers, body) = split_entity(raw)?;
    if headers.is_empty() {
        return Err(invalid("the message has no headers"));
    }
    let addresses = |name: &str| -> Vec<String> {
        headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .flat_map(|(_, v)| split_list(v))
            .map(|a| decode_words(&a))
            .collect()
    };
    let mut out = Parsed {
        from: addresses("from").into_iter().next(),
        to: addresses("to"),
        cc: addresses("cc"),
        bcc: addresses("bcc"),
        reply_to: addresses("reply-to"),
        subject: header(&headers, "subject").map(decode_words),
        ..Parsed::default()
    };
    // Decoding must not smuggle line breaks back into a header value.
    for (what, value) in out
        .from
        .iter()
        .chain(&out.to)
        .chain(&out.cc)
        .chain(&out.bcc)
        .chain(&out.reply_to)
        .map(|a| ("an address", a))
        .chain(out.subject.iter().map(|s| ("the subject", s)))
    {
        crate::address::check_field(what, value)?;
    }
    walk(&headers, body, 0, &mut 0, &mut out)?;
    out.headers = headers;
    Ok(out)
}
