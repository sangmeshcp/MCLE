//! The XML API's object requests (`GET`, `HEAD`, `PUT` and `DELETE` of `/<bucket>/<object>`),
//! which signed URLs use. Each is rewritten to the JSON API request that does the same, so that
//! behaviour, IAM, faults and coverage are one; only the answer is shaped differently.

use base64::Engine as _;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::RequestHead;
use mcle_sdk::util::{parse_query, percent_decode};
use mcle_sdk::{Body, CloudError, OpOutput};
use serde_json::Value;

/// Marks a rewritten request; only `normalize` sets it. The value is the method the client sent.
pub const HEADER: &str = "x-mcle-gcs-xml";
/// The wire protocol of a rewritten request.
pub const PROTOCOL: &str = "gcsXml";

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// Query parameters of a plain object request. Anything else (`acl`, `uploads`, `uploadId`)
/// asks for something else and is left as it is.
const PLAIN: [&str; 4] = [
    "generation",
    "userProject",
    "response-content-type",
    "response-content-disposition",
];

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The host without its port, and the bucket a virtual-hosted request names in it.
fn storage_host(host: &str) -> (bool, Option<String>) {
    let host = host.split(':').next().unwrap_or(host).to_ascii_lowercase();
    if matches!(
        host.as_str(),
        "storage.googleapis.com" | "commondatastorage.googleapis.com"
    ) {
        return (true, None);
    }
    match host.strip_suffix(".storage.googleapis.com") {
        Some(bucket) => (true, Some(bucket.to_string())),
        None => (false, None),
    }
}

/// The Node client leaves `/storage/v1` out of a custom endpoint. Bucket names have at least
/// three characters, so `/b` is never an XML API bucket.
fn restore_json_prefix(head: &mut RequestHead) {
    let storage = storage_host(&head.host).0 || !head.host.contains(".googleapis.com");
    if storage && (head.path == "/b" || head.path.starts_with("/b/")) {
        head.path = format!("/storage/v1{}", head.path);
    }
}

pub fn normalize(mut head: RequestHead) -> RequestHead {
    head.headers.retain(|(k, _)| k != HEADER);
    restore_json_prefix(&mut head);
    let query = parse_query(&head.query);
    let signed = query.iter().any(|(k, _)| k == "X-Goog-Algorithm");
    let (storage, virtual_bucket) = storage_host(&head.host);
    let other_api = !storage && head.host.contains(".googleapis.com");
    if !(storage || signed && !other_api) {
        return head;
    }
    const JSON: [&str; 6] = [
        "/storage/v1",
        "/upload/",
        "/download/",
        "/batch",
        "/discovery/",
        "/$discovery",
    ];
    if JSON.iter().any(|p| head.path.starts_with(p)) || head.path.starts_with("/_") {
        return head;
    }
    let path = head.path.trim_start_matches('/');
    let (bucket, object) = match &virtual_bucket {
        Some(b) => (b.clone(), path.to_string()),
        None => match path.split_once('/') {
            Some((b, o)) => (b.to_string(), o.to_string()),
            None => return head,
        },
    };
    let plain = query
        .iter()
        .all(|(k, _)| k.starts_with("X-Goog-") || PLAIN.contains(&k.as_str()));
    let other = ["x-goog-copy-source", "x-goog-resumable"]
        .iter()
        .any(|h| head.header(h).is_some());
    let method = head.method.clone();
    if bucket.len() < 3
        || object.is_empty()
        || !plain
        || other
        || !matches!(method.as_str(), "GET" | "HEAD" | "PUT" | "DELETE")
    {
        return head;
    }
    let object = encode(&percent_decode(&object));
    let bucket = encode(&percent_decode(&bucket));
    let mut extra = Vec::new();
    for (header, parameter) in [
        ("x-goog-if-generation-match", "ifGenerationMatch"),
        ("x-goog-if-metageneration-match", "ifMetagenerationMatch"),
    ] {
        if let Some(v) = head.header(header) {
            extra.push(format!("{parameter}={}", encode(v)));
        }
    }
    match method.as_str() {
        "PUT" => {
            head.method = "POST".into();
            head.path = format!("/upload/storage/v1/b/{bucket}/o");
            extra.push(format!("uploadType=media&name={object}"));
        }
        "DELETE" => head.path = format!("/storage/v1/b/{bucket}/o/{object}"),
        _ => {
            head.method = "GET".into();
            head.path = format!("/download/storage/v1/b/{bucket}/o/{object}");
        }
    }
    for part in extra {
        if !head.query.is_empty() {
            head.query.push('&');
        }
        head.query.push_str(&part);
    }
    head.headers.push((HEADER.into(), method));
    head
}

/// The account a V4 signed URL was signed by. The signature itself is not verified, as bearer
/// tokens are not.
pub fn signer(head: &RequestHead) -> Option<String> {
    head.header(HEADER)?;
    let query = parse_query(&head.query);
    let get = |k: &str| query.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    get("X-Goog-Signature").filter(|s| !s.is_empty())?;
    let credential = get("X-Goog-Credential")?;
    let email = credential.split('/').next()?;
    email.contains('@').then(|| email.to_string())
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn render_error(err: &CloudError) -> OpOutput {
    let no_bucket = err.message.contains("bucket does not exist");
    let code = match err.kind {
        _ if !err.code.is_empty() && err.code != "FAILED_PRECONDITION" => err.code.as_str(),
        _ if err.http_status == 412 => "PreconditionFailed",
        _ if err.http_status == 416 => "InvalidRange",
        ErrorKind::NotFound if no_bucket => "NoSuchBucket",
        ErrorKind::NotFound => "NoSuchKey",
        ErrorKind::AccessDenied => "AccessDenied",
        ErrorKind::Unauthenticated => "AuthenticationRequired",
        ErrorKind::NotImplemented => "NotImplemented",
        ErrorKind::Throttled => "SlowDown",
        ErrorKind::Internal => "InternalError",
        _ => "InvalidArgument",
    };
    let message = match code {
        "NoSuchKey" => "The specified key does not exist.",
        "NoSuchBucket" => "The specified bucket does not exist.",
        "AccessDenied" => "Access denied.",
        _ => err.message.as_str(),
    };
    let body = format!(
        "<?xml version='1.0' encoding='UTF-8'?><Error><Code>{}</Code><Message>{}</Message>\
         <Details>{}</Details></Error>",
        escape(code),
        escape(message),
        escape(&err.message),
    );
    let mut out = OpOutput::empty(err.http_status);
    out.body = Body::Bytes {
        content_type: "application/xml; charset=UTF-8".into(),
        data: body.into(),
    };
    out
}

fn set(out: &mut OpOutput, name: &str, value: String) {
    out.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
    out.headers.push((name.to_string(), value));
}

/// The XML API's ETag is the object's MD5 in hex.
fn etag(md5: &str) -> Option<String> {
    let bytes = B64.decode(md5).ok()?;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Some(format!("\"{hex}\""))
}

/// An upload answers with headers alone, and a download names its ETag as the XML API does.
pub fn render_output(mut out: OpOutput) -> OpOutput {
    let resource = match &out.body {
        Body::Json(v) if v["kind"] == "storage#object" => Some(v.clone()),
        _ => None,
    };
    if let Some(o) = resource {
        let text = |k: &str| o[k].as_str().unwrap_or_default().to_string();
        let mut hashes = format!("crc32c={}", text("crc32c"));
        if let Some(md5) = o.get("md5Hash").and_then(Value::as_str) {
            hashes.push_str(&format!(",md5={md5}"));
        }
        let mut answer = OpOutput::empty(200);
        answer.headers = out.headers;
        set(&mut answer, "x-goog-hash", hashes);
        set(&mut answer, "x-goog-generation", text("generation"));
        set(&mut answer, "x-goog-metageneration", text("metageneration"));
        set(&mut answer, "x-goog-stored-content-length", text("size"));
        if let Some(etag) = o["md5Hash"].as_str().and_then(etag) {
            set(&mut answer, "etag", etag);
        }
        return answer;
    }
    let md5 = out
        .headers
        .iter()
        .find(|(k, _)| k == "x-goog-hash")
        .and_then(|(_, v)| v.split(",md5=").nth(1))
        .and_then(etag);
    if let Some(tag) = md5 {
        set(&mut out, "etag", tag);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(method: &str, host: &str, path: &str, query: &str) -> RequestHead {
        normalize(RequestHead {
            method: method.into(),
            path: path.into(),
            query: query.into(),
            host: host.into(),
            headers: Vec::new(),
        })
    }

    #[test]
    fn rewrites_only_plain_object_requests() {
        let gcs = "storage.googleapis.com";
        let get = head("GET", gcs, "/bkt/a%20b/c+d", "");
        assert_eq!(get.path, "/download/storage/v1/b/bkt/o/a%20b%2Fc%2Bd");
        let put = head("PUT", "bkt.storage.googleapis.com:443", "/k", "");
        assert_eq!(put.method, "POST");
        assert_eq!(put.query, "uploadType=media&name=k");
        for (method, path, query) in [
            ("GET", "/storage/v1/b/bkt/o/k", ""),
            ("GET", "/bkt", ""),
            ("GET", "/bkt/k", "acl"),
            ("POST", "/bkt/k", "uploads"),
        ] {
            let same = head(method, gcs, path, query);
            assert_eq!((same.path.as_str(), same.headers.len()), (path, 0));
        }
        assert_eq!(head("GET", "localhost:1", "/bkt/k", "").path, "/bkt/k");
        assert_eq!(
            head("GET", "localhost:1", "/b/bkt/o", "").path,
            "/storage/v1/b/bkt/o"
        );
        let forged = normalize(RequestHead {
            path: "/bkt".into(),
            host: gcs.into(),
            headers: vec![(HEADER.into(), "GET".into())],
            ..head("GET", gcs, "/bkt", "")
        });
        assert!(forged.headers.is_empty());
    }
}
