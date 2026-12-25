#![forbid(unsafe_code)]
//! The OCI distribution API over the registry engine, for `docker`, `crane`, `oras` and every
//! cloud's registry clients. Any credentials are accepted; a user name or password that is a
//! sandbox access key selects that sandbox.

use base64::Engine as _;
use bytes::Bytes;
use http::{HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder;
use mcle_engine_registry::{RegistryEngine, RegistryError, OCI_INDEX};
use mcle_sdk::{Host, SandboxId, WireServer};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

mod acr;

/// Maps a user name or password (e.g. a sandbox access key) to a sandbox.
pub type Resolver = Arc<dyn Fn(&str) -> Option<SandboxId> + Send + Sync>;

type Reply = Response<Full<Bytes>>;

pub struct OciServer {
    host: Host,
    resolve: Option<Resolver>,
    tls: Option<tokio_rustls::TlsAcceptor>,
}

impl OciServer {
    pub fn new(host: &Host) -> Self {
        OciServer {
            host: host.clone(),
            resolve: None,
            tls: None,
        }
    }

    pub fn with_resolver(mut self, r: Resolver) -> Self {
        self.resolve = Some(r);
        self
    }

    /// Serves TLS on the same port; a connection is TLS when it opens with a handshake record.
    pub fn with_tls(mut self, a: tokio_rustls::TlsAcceptor) -> Self {
        self.tls = Some(a);
        self
    }
}

#[async_trait::async_trait]
impl WireServer for OciServer {
    fn name(&self) -> &'static str {
        "registry"
    }

    fn default_port(&self) -> u16 {
        5000
    }

    async fn serve(&self, listener: std::net::TcpListener) -> Result<(), String> {
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let base = self.host.config().public_base_url;
        let host = base.split("://").last().unwrap_or(&base);
        let host = host
            .rsplit_once(':')
            .map_or(host, |(h, _)| h)
            .trim_end_matches('/');
        mcle_engine_registry::advertise(&format!("{host}:{port}"));
        let l = tokio::net::TcpListener::from_std(listener).map_err(|e| e.to_string())?;
        let reg = Arc::new(Registry {
            engine: RegistryEngine::new(&self.host),
            resolve: self.resolve.clone(),
        });
        loop {
            let (stream, _) = match l.accept().await {
                Ok(a) => a,
                Err(e) => {
                    tracing::warn!(error = %e, "registry accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            };
            let reg = reg.clone();
            let tls = self.tls.clone();
            tokio::spawn(async move {
                let svc = |secure: bool| {
                    let reg = reg.clone();
                    service_fn(move |req| {
                        let reg = reg.clone();
                        async move { Ok::<_, std::convert::Infallible>(reg.handle(req, secure).await) }
                    })
                };
                let builder = Builder::new(TokioExecutor::new());
                let mut first = [0u8; 1];
                let result = match tls {
                    Some(a) if matches!(stream.peek(&mut first).await, Ok(1) if first[0] == 0x16) => {
                        match a.accept(stream).await {
                            Ok(s) => builder.serve_connection(TokioIo::new(s), svc(true)).await,
                            Err(e) => {
                                tracing::debug!(error = %e, "registry TLS handshake failed");
                                return;
                            }
                        }
                    }
                    _ => {
                        builder
                            .serve_connection(TokioIo::new(stream), svc(false))
                            .await
                    }
                };
                if let Err(e) = result {
                    tracing::debug!(error = %e, "registry connection closed");
                }
            });
        }
    }
}

struct Registry {
    engine: RegistryEngine,
    resolve: Option<Resolver>,
}

/// What a `/v2/{name}/...` path addresses.
#[derive(Debug, PartialEq)]
enum Target<'a> {
    Base,
    Catalog,
    Tags(&'a str),
    Manifest(&'a str, &'a str),
    Blob(&'a str, &'a str),
    Uploads(&'a str),
    Upload(&'a str, &'a str),
    Referrers(&'a str, &'a str),
}

fn target<'a>(path: &'a str) -> Option<Target<'a>> {
    let rest = path.strip_prefix("/v2")?;
    if rest.is_empty() || rest == "/" {
        return Some(Target::Base);
    }
    let rest = rest.strip_prefix('/')?;
    if rest == "_catalog" {
        return Some(Target::Catalog);
    }
    if let Some(name) = rest.strip_suffix("/tags/list") {
        return Some(Target::Tags(name));
    }
    if let Some(name) = rest
        .strip_suffix("/blobs/uploads/")
        .or_else(|| rest.strip_suffix("/blobs/uploads"))
    {
        return Some(Target::Uploads(name));
    }
    for (marker, make) in [
        (
            "/blobs/uploads/",
            Target::Upload as fn(&'a str, &'a str) -> Target<'a>,
        ),
        ("/manifests/", Target::Manifest),
        ("/blobs/", Target::Blob),
        ("/referrers/", Target::Referrers),
    ] {
        if let Some(i) = rest.rfind(marker) {
            let (name, r) = (&rest[..i], &rest[i + marker.len()..]);
            if !name.is_empty() && !r.is_empty() && !r.contains('/') {
                return Some(make(name, r));
            }
        }
    }
    None
}

fn decode(s: &str) -> String {
    decode_with(s, true)
}

/// Percent-decodes `s`; `plus` also turns `+` into a space, as in query strings.
fn decode_with(s: &str, plus: bool) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = b
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match (b[i], hex) {
            (b'%', Some(v)) => {
                out.push(v);
                i += 3;
                continue;
            }
            (b'+', _) if plus => out.push(b' '),
            (c, _) => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query(q: Option<&str>) -> HashMap<String, String> {
    q.unwrap_or("")
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (decode(k), decode(v))
        })
        .collect()
}

fn reply(status: StatusCode, body: Bytes, headers: &[(&str, String)]) -> Reply {
    let mut r = Response::new(Full::new(body));
    *r.status_mut() = status;
    let h = r.headers_mut();
    h.insert(
        "docker-distribution-api-version",
        HeaderValue::from_static("registry/2.0"),
    );
    for (k, v) in headers {
        if let (Ok(k), Ok(v)) = (
            http::HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            h.insert(k, v);
        }
    }
    r
}

fn json_reply(status: StatusCode, v: &Value, headers: &[(&str, String)]) -> Reply {
    let mut hs = vec![("content-type", "application/json".to_string())];
    hs.extend(headers.iter().cloned());
    reply(status, Bytes::from(v.to_string()), &hs)
}

fn error(e: &RegistryError) -> Reply {
    let status = match e {
        RegistryError::BlobUnknown
        | RegistryError::BlobUploadUnknown
        | RegistryError::ManifestUnknown
        | RegistryError::NameUnknown => StatusCode::NOT_FOUND,
        RegistryError::BlobUploadInvalid(_) => StatusCode::RANGE_NOT_SATISFIABLE,
        RegistryError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::BAD_REQUEST,
    };
    json_reply(
        status,
        &json!({"errors": [{"code": e.code(), "message": e.message(), "detail": {}}]}),
        &[],
    )
}

fn unsupported() -> Reply {
    json_reply(
        StatusCode::METHOD_NOT_ALLOWED,
        &json!({"errors": [{"code": "UNSUPPORTED", "message": "the operation is unsupported", "detail": {}}]}),
        &[],
    )
}

/// The `Range` header value for `n` bytes received.
fn range(n: u64) -> String {
    format!("0-{}", n.saturating_sub(1))
}

/// `start` of a `Content-Range: start-end` (optionally `bytes start-end/total`).
fn chunk_start(v: Option<&str>) -> Option<u64> {
    let v = v?.trim().trim_start_matches("bytes").trim();
    v.split(['-', '/']).next()?.trim().parse().ok()
}

/// The inclusive byte range a `Range: bytes=a-b` header asks for within `len` bytes.
fn byte_range(v: Option<&str>, len: u64) -> Option<(u64, u64)> {
    let spec = v?.trim().strip_prefix("bytes=")?;
    let (a, b) = spec.split_once('-')?;
    if len == 0 {
        return None;
    }
    let (a, b) = match (a.trim(), b.trim()) {
        ("", n) => {
            let n: u64 = n.parse().ok()?;
            (len.saturating_sub(n), len - 1)
        }
        (a, "") => (a.parse().ok()?, len - 1),
        (a, b) => (a.parse().ok()?, b.parse::<u64>().ok()?.min(len - 1)),
    };
    (a <= b && a < len).then_some((a, b))
}

fn paginate(path: &str, items: &[String], n: Option<usize>) -> Vec<(&'static str, String)> {
    match (n, items.last()) {
        (Some(n), Some(last)) if items.len() == n => {
            vec![("link", format!("<{path}?last={last}&n={n}>; rel=\"next\""))]
        }
        _ => Vec::new(),
    }
}

impl Registry {
    fn resolve(&self, s: &str) -> Option<SandboxId> {
        if let Some(sb) = mcle_engine_registry::token_sandbox(s) {
            return Some(sb);
        }
        self.resolve.as_ref().and_then(|r| r(s))
    }

    /// The sandbox the request's credentials select: a token this registry issued, or a user
    /// name or password that is a sandbox access key. Other credentials get the default
    /// sandbox; no credentials, none.
    fn sandbox(&self, auth: Option<&str>) -> Option<SandboxId> {
        let auth = auth?;
        if let Some(t) = auth.strip_prefix("Bearer ") {
            return Some(self.resolve(t.trim()).unwrap_or_default());
        }
        let b = auth.strip_prefix("Basic ")?;
        let raw = base64::engine::general_purpose::STANDARD
            .decode(b.trim())
            .unwrap_or_default();
        let raw = String::from_utf8_lossy(&raw).into_owned();
        let (user, pass) = raw.split_once(':').unwrap_or((&raw, ""));
        Some(
            self.resolve(user)
                .or_else(|| self.resolve(pass))
                .unwrap_or_default(),
        )
    }

    /// The token endpoint of the Docker token flow, and Azure Container Registry's
    /// `/oauth2/exchange` and `/oauth2/token`. Every request gets a token for the sandbox its
    /// credentials select.
    fn token(&self, path: &str, auth: Option<&str>, form: &HashMap<String, String>) -> Reply {
        let sb = self
            .sandbox(auth)
            .or_else(|| {
                ["refresh_token", "access_token", "password", "username"]
                    .iter()
                    .find_map(|k| form.get(*k).and_then(|v| self.resolve(v)))
            })
            .unwrap_or_default();
        let token = mcle_engine_registry::token(&sb);
        let body = if path.ends_with("exchange") {
            json!({"refresh_token": token})
        } else {
            json!({"token": token, "access_token": token, "refresh_token": token, "expires_in": 3600})
        };
        json_reply(StatusCode::OK, &body, &[])
    }

    async fn handle(&self, req: Request<hyper::body::Incoming>, secure: bool) -> Reply {
        let auth = req
            .headers()
            .get(http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        // HTTP/2 names the host in the request target instead of a header.
        let authority = req
            .uri()
            .authority()
            .map(http::uri::Authority::as_str)
            .or_else(|| req.headers().get(http::header::HOST)?.to_str().ok())
            .unwrap_or("localhost")
            .to_string();
        let method = req.method().clone();
        let path = decode_with(req.uri().path(), false);
        let q = query(req.uri().query());
        let header = |k: &str| {
            req.headers()
                .get(k)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        let (content_type, content_range, range_h) = (
            header("content-type"),
            header("content-range"),
            header("range"),
        );
        let body = match req.into_body().collect().await {
            Ok(b) => b.to_bytes(),
            Err(e) => {
                return reply(
                    StatusCode::BAD_REQUEST,
                    Bytes::from(format!("failed to read body: {e}")),
                    &[],
                )
            }
        };
        if matches!(
            path.as_str(),
            "/token" | "/oauth2/exchange" | "/oauth2/token"
        ) {
            let mut form = q.clone();
            form.extend(query(std::str::from_utf8(&body).ok()));
            return self.token(&path, auth.as_deref(), &form);
        }
        // A `token` query parameter stands in for credentials, as in presigned layer URLs.
        let presigned = q
            .get("token")
            .and_then(|t| mcle_engine_registry::token_sandbox(t));
        let Some(sb) = self.sandbox(auth.as_deref()).or(presigned) else {
            let scheme = if secure && !loopback(&authority) {
                "https"
            } else {
                "http"
            };
            return json_reply(
                StatusCode::UNAUTHORIZED,
                &json!({"errors": [{"code": "UNAUTHORIZED", "message": "authentication required", "detail": {}}]}),
                &[(
                    "www-authenticate",
                    format!(
                        "Bearer realm=\"{scheme}://{authority}/token\",service=\"{authority}\",scope=\"{}\"",
                        scope(&path, &method)
                    ),
                )],
            );
        };
        if let Some(rest) = path.strip_prefix("/acr/v1/") {
            return acr::handle(&self.engine, &sb, &method, rest, &q, &body, &authority);
        }
        let Some(t) = target(&path) else {
            return error(&RegistryError::NameUnknown);
        };
        let e = &self.engine;
        let res: Result<Reply, RegistryError> = match (&method, t) {
            (&Method::GET | &Method::HEAD, Target::Base) => {
                Ok(json_reply(StatusCode::OK, &json!({}), &[]))
            }
            (&Method::GET, Target::Catalog) => {
                let n = q.get("n").and_then(|n| n.parse().ok());
                let repos = e.repositories(&sb, q.get("last").map(String::as_str), n);
                let link = paginate("/v2/_catalog", &repos, n);
                Ok(json_reply(
                    StatusCode::OK,
                    &json!({"repositories": repos}),
                    &link,
                ))
            }
            (&Method::GET, Target::Tags(name)) => {
                let n = q.get("n").and_then(|n| n.parse().ok());
                e.tags(&sb, name, q.get("last").map(String::as_str), n)
                    .map(|tags| {
                        let link = paginate(&format!("/v2/{name}/tags/list"), &tags, n);
                        json_reply(StatusCode::OK, &json!({"name": name, "tags": tags}), &link)
                    })
            }
            (&Method::GET | &Method::HEAD, Target::Manifest(name, r)) => {
                e.manifest(&sb, name, r).map(|(d, m)| {
                    let hs = [
                        ("content-type", m.media_type.clone()),
                        ("docker-content-digest", d),
                        ("content-length", m.data.len().to_string()),
                    ];
                    let body = if method == Method::HEAD {
                        Bytes::new()
                    } else {
                        Bytes::from(m.data)
                    };
                    reply(StatusCode::OK, body, &hs)
                })
            }
            (&Method::PUT, Target::Manifest(name, r)) => e
                .put_manifest(&sb, name, r, content_type.as_deref(), body.to_vec())
                .map(|d| {
                    let mut hs = vec![
                        ("location", format!("/v2/{name}/manifests/{d}")),
                        ("docker-content-digest", d.clone()),
                    ];
                    let doc: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    if let Some(s) = doc.pointer("/subject/digest").and_then(Value::as_str) {
                        hs.push(("oci-subject", s.to_string()));
                    }
                    reply(StatusCode::CREATED, Bytes::new(), &hs)
                }),
            (&Method::DELETE, Target::Manifest(name, r)) => e
                .delete_manifest(&sb, name, r)
                .map(|()| reply(StatusCode::ACCEPTED, Bytes::new(), &[])),
            (&Method::GET | &Method::HEAD, Target::Blob(_, d)) => match e.blob(&sb, d) {
                None => Err(RegistryError::BlobUnknown),
                Some(data) => {
                    let len = data.len() as u64;
                    let mut hs = vec![
                        ("docker-content-digest", d.to_string()),
                        ("content-type", "application/octet-stream".to_string()),
                        ("accept-ranges", "bytes".to_string()),
                    ];
                    let (status, data) = match byte_range(range_h.as_deref(), len) {
                        Some((a, b)) if method == Method::GET => {
                            hs.push(("content-range", format!("bytes {a}-{b}/{len}")));
                            (
                                StatusCode::PARTIAL_CONTENT,
                                data[a as usize..=b as usize].to_vec(),
                            )
                        }
                        _ => (StatusCode::OK, data),
                    };
                    hs.push(("content-length", data.len().to_string()));
                    let body = if method == Method::HEAD {
                        Bytes::new()
                    } else {
                        Bytes::from(data)
                    };
                    Ok(reply(status, body, &hs))
                }
            },
            (&Method::DELETE, Target::Blob(_, d)) => {
                if e.delete_blob(&sb, d) {
                    Ok(reply(StatusCode::ACCEPTED, Bytes::new(), &[]))
                } else {
                    Err(RegistryError::BlobUnknown)
                }
            }
            (&Method::POST, Target::Uploads(name)) => self.start(&sb, name, &q, &body),
            (&Method::GET, Target::Upload(name, id)) => e.upload_size(&sb, name, id).map(|n| {
                reply(
                    StatusCode::NO_CONTENT,
                    Bytes::new(),
                    &[
                        ("location", format!("/v2/{name}/blobs/uploads/{id}")),
                        ("range", range(n)),
                        ("docker-upload-uuid", id.to_string()),
                    ],
                )
            }),
            (&Method::PATCH, Target::Upload(name, id)) => e
                .append_upload(&sb, name, id, chunk_start(content_range.as_deref()), &body)
                .map(|n| {
                    reply(
                        StatusCode::ACCEPTED,
                        Bytes::new(),
                        &[
                            ("location", format!("/v2/{name}/blobs/uploads/{id}")),
                            ("range", range(n)),
                            ("docker-upload-uuid", id.to_string()),
                        ],
                    )
                }),
            (&Method::PUT, Target::Upload(name, id)) => {
                let d = q.get("digest").cloned().unwrap_or_default();
                e.finish_upload(&sb, name, id, &d, &body)
                    .map(|()| blob_created(name, &d))
            }
            (&Method::DELETE, Target::Upload(name, id)) => {
                if e.cancel_upload(&sb, name, id) {
                    Ok(reply(StatusCode::NO_CONTENT, Bytes::new(), &[]))
                } else {
                    Err(RegistryError::BlobUploadUnknown)
                }
            }
            (&Method::GET, Target::Referrers(name, d)) => {
                let filter = q.get("artifactType").map(String::as_str);
                e.referrers(&sb, name, d, filter).map(|refs| {
                    let manifests: Vec<Value> = refs
                        .into_iter()
                        .map(|r| {
                            let mut m = json!({"mediaType": r.media_type, "digest": r.digest, "size": r.size});
                            if let Some(a) = r.artifact_type {
                                m["artifactType"] = json!(a);
                            }
                            if let Some(a) = r.annotations {
                                m["annotations"] = a;
                            }
                            m
                        })
                        .collect();
                    let doc = json!({"schemaVersion": 2, "mediaType": OCI_INDEX, "manifests": manifests});
                    let mut hs = vec![("content-type", OCI_INDEX.to_string())];
                    if filter.is_some() {
                        hs.push(("oci-filters-applied", "artifactType".to_string()));
                    }
                    reply(StatusCode::OK, Bytes::from(doc.to_string()), &hs)
                })
            }
            _ => return unsupported(),
        };
        res.unwrap_or_else(|e| error(&e))
    }

    fn start(
        &self,
        sb: &SandboxId,
        name: &str,
        q: &HashMap<String, String>,
        body: &Bytes,
    ) -> Result<Reply, RegistryError> {
        let e = &self.engine;
        if let Some(d) = q.get("mount") {
            if e.blob(sb, d).is_some() {
                return Ok(blob_created(name, d));
            }
        }
        if let Some(d) = q.get("digest") {
            e.put_blob(sb, d, body.to_vec())?;
            return Ok(blob_created(name, d));
        }
        let id = e.start_upload(sb, name)?;
        Ok(reply(
            StatusCode::ACCEPTED,
            Bytes::new(),
            &[
                ("location", format!("/v2/{name}/blobs/uploads/{id}")),
                ("range", "0-0".to_string()),
                ("docker-upload-uuid", id),
            ],
        ))
    }
}

/// Whether `authority` names this machine. Docker accepts any certificate from such a registry
/// but not from its token endpoint, which this port also serves without TLS.
fn loopback(authority: &str) -> bool {
    let host = authority
        .rsplit_once(':')
        .filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit()))
        .map_or(authority, |(host, _)| host);
    host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// The access a request needs, as a token scope: `repository:<name>:<actions>`.
fn scope(path: &str, method: &Method) -> String {
    let actions = match *method {
        Method::GET | Method::HEAD => "pull",
        Method::DELETE => "delete",
        _ => "pull,push",
    };
    let name = path
        .strip_prefix("/acr/v1/")
        .map(|r| {
            ["/_tags", "/_manifests"]
                .iter()
                .find_map(|m| r.find(m).map(|i| &r[..i]))
                .unwrap_or(r)
        })
        .or_else(|| match target(path)? {
            Target::Tags(n)
            | Target::Manifest(n, _)
            | Target::Blob(n, _)
            | Target::Uploads(n)
            | Target::Upload(n, _)
            | Target::Referrers(n, _) => Some(n),
            Target::Base | Target::Catalog => None,
        });
    match name {
        Some(n) if n != "_catalog" => format!("repository:{n}:{actions}"),
        _ => "registry:catalog:*".to_string(),
    }
}

fn blob_created(name: &str, d: &str) -> Reply {
    reply(
        StatusCode::CREATED,
        Bytes::new(),
        &[
            ("location", format!("/v2/{name}/blobs/{d}")),
            ("docker-content-digest", d.to_string()),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_targets() {
        assert_eq!(target("/v2/"), Some(Target::Base));
        assert_eq!(target("/v2/_catalog"), Some(Target::Catalog));
        assert_eq!(target("/v2/a/b/tags/list"), Some(Target::Tags("a/b")));
        assert_eq!(
            target("/v2/a/b/manifests/v1"),
            Some(Target::Manifest("a/b", "v1"))
        );
        assert_eq!(
            target("/v2/a/blobs/sha256:00"),
            Some(Target::Blob("a", "sha256:00"))
        );
        assert_eq!(
            target("/v2/a/b/blobs/uploads/"),
            Some(Target::Uploads("a/b"))
        );
        assert_eq!(
            target("/v2/a/blobs/uploads/123"),
            Some(Target::Upload("a", "123"))
        );
        assert_eq!(
            target("/v2/a/referrers/sha256:00"),
            Some(Target::Referrers("a", "sha256:00"))
        );
        assert_eq!(target("/v3/a"), None);
    }

    #[test]
    fn loopback_names() {
        for yes in [
            "localhost",
            "localhost:5000",
            "127.0.0.1:5000",
            "[::1]:5000",
        ] {
            assert!(loopback(yes), "{yes}");
        }
        for no in [
            "localhost.example.com:5000",
            "10.0.0.1:5000",
            "example.com",
            "",
        ] {
            assert!(!loopback(no), "{no}");
        }
    }

    #[test]
    fn parses_ranges_and_queries() {
        assert_eq!(chunk_start(Some("5-9")), Some(5));
        assert_eq!(chunk_start(Some("bytes 0-3/4")), Some(0));
        assert_eq!(byte_range(Some("bytes=2-"), 10), Some((2, 9)));
        assert_eq!(byte_range(Some("bytes=-3"), 10), Some((7, 9)));
        assert_eq!(byte_range(Some("bytes=12-"), 10), None);
        assert_eq!(range(0), "0-0");
        assert_eq!(range(5), "0-4");
        let q = query(Some("digest=sha256%3Aab&n=2"));
        assert_eq!(q["digest"], "sha256:ab");
        assert_eq!(q["n"], "2");
    }
}
