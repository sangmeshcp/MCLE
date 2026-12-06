#![forbid(unsafe_code)]
//! Fan-out shared by every topic facade: filter policies that decide which subscriptions get a
//! message, and HTTP push delivery with retries. Facades keep topics and subscriptions as CRUD
//! records, shape each delivery for their wire format, and deliver pull subscriptions through
//! the queue engine.

pub mod filter;
pub mod relay;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use mcle_sdk::{Host, SandboxId, Store};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use time::OffsetDateTime;

const NS: &str = "push-deliveries";
/// Deliveries kept per sandbox for inspection.
const KEEP: usize = 200;

#[derive(Clone, Debug, PartialEq)]
pub struct Push {
    /// `POST` when empty.
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retry {
    /// Attempts after the first.
    pub retries: u32,
    /// Delay before the first retry; each later one doubles it.
    pub backoff: Duration,
}

impl Default for Retry {
    fn default() -> Self {
        Retry {
            retries: 3,
            backoff: Duration::from_millis(500),
        }
    }
}

/// The outcome of one push, newest last.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Delivery {
    pub url: String,
    pub attempts: u32,
    /// Status of the last attempt; `None` when it could not connect.
    pub status: Option<u16>,
    pub delivered: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub finished: OffsetDateTime,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Log {
    deliveries: Vec<Delivery>,
}

#[derive(Clone)]
pub struct Pusher {
    log: Store<Log>,
    host: Host,
}

static LOG: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl Pusher {
    pub fn new(host: &Host) -> Self {
        Pusher {
            log: Store::new(host.state.clone(), NS),
            host: host.clone(),
        }
    }

    /// Delivers in the background: a 2xx answer succeeds, anything else is retried. Without a
    /// Tokio runtime nothing is sent.
    pub fn push(&self, sb: &SandboxId, p: Push, retry: Retry) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let me = self.clone();
        let sb = sb.clone();
        rt.spawn(async move {
            let d = me.deliver(&p, retry).await;
            me.record(&sb, d);
        });
    }

    /// Delivers and waits for the outcome.
    pub async fn deliver(&self, p: &Push, retry: Retry) -> Delivery {
        let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();
        let mut delay = retry.backoff;
        let mut attempts = 0;
        let mut status = None;
        loop {
            attempts += 1;
            status = match send(&client, p).await {
                Some(s) => Some(s),
                None => status,
            };
            let ok = status.is_some_and(|s| (200..300).contains(&s));
            if ok || attempts > retry.retries {
                return Delivery {
                    url: p.url.clone(),
                    attempts,
                    status,
                    delivered: ok,
                    finished: self.host.clock.now(),
                };
            }
            tokio::time::sleep(delay).await;
            delay *= 2;
        }
    }

    fn record(&self, sb: &SandboxId, d: Delivery) {
        let _g = LOG.lock();
        let mut log = self.log.get(sb, "log").unwrap_or_default();
        log.deliveries.push(d);
        let extra = log.deliveries.len().saturating_sub(KEEP);
        log.deliveries.drain(..extra);
        let _ = self.log.put(sb, "log", &log);
    }

    /// Finished pushes in this sandbox, oldest first.
    pub fn deliveries(&self, sb: &SandboxId) -> Vec<Delivery> {
        self.log.get(sb, "log").unwrap_or_default().deliveries
    }
}

async fn send(
    client: &Client<hyper_util::client::legacy::connect::HttpConnector, Full<Bytes>>,
    p: &Push,
) -> Option<u16> {
    let method = if p.method.is_empty() {
        "POST"
    } else {
        &p.method
    };
    let mut req = http::Request::builder().method(method).uri(&p.url);
    for (k, v) in &p.headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let req = req.body(Full::new(Bytes::from(p.body.clone()))).ok()?;
    let resp = tokio::time::timeout(Duration::from_secs(15), client.request(req))
        .await
        .ok()?
        .ok()?;
    let status = resp.status().as_u16();
    let _ = resp.into_body().collect().await;
    Some(status)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    fn host() -> Host {
        mcle_core::build_host(&mcle_core::CoreOptions::default()).unwrap()
    }

    /// A server that fails the first `fail` requests, then answers 200.
    async fn server(fail: u32) -> (String, Arc<AtomicU32>) {
        let hits = Arc::new(AtomicU32::new(0));
        let seen = hits.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let seen = seen.clone();
                tokio::spawn(async move {
                    let svc = hyper::service::service_fn(move |_req| {
                        let n = seen.fetch_add(1, Ordering::SeqCst);
                        let status = if n < fail { 500 } else { 200 };
                        async move {
                            Ok::<_, std::convert::Infallible>(
                                http::Response::builder()
                                    .status(status)
                                    .body(Full::new(Bytes::new()))
                                    .unwrap(),
                            )
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(hyper_util::rt::TokioIo::new(stream), svc)
                        .await;
                });
            }
        });
        (format!("http://{addr}/hook"), hits)
    }

    #[tokio::test]
    async fn retries_until_the_endpoint_accepts() {
        let (url, hits) = server(2).await;
        let p = Pusher::new(&host());
        let retry = Retry {
            retries: 3,
            backoff: Duration::from_millis(1),
        };
        let push = Push {
            method: String::new(),
            url,
            headers: vec![("content-type".into(), "text/plain".into())],
            body: "hi".into(),
        };
        let d = p.deliver(&push, retry).await;
        assert!(d.delivered);
        assert_eq!(d.attempts, 3);
        assert_eq!(hits.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn gives_up_after_the_last_retry() {
        let (url, _) = server(10).await;
        let p = Pusher::new(&host());
        let retry = Retry {
            retries: 1,
            backoff: Duration::from_millis(1),
        };
        let push = Push {
            method: String::new(),
            url,
            headers: vec![],
            body: String::new(),
        };
        let d = p.deliver(&push, retry).await;
        assert!(!d.delivered);
        assert_eq!((d.attempts, d.status), (2, Some(500)));
        p.record(&SandboxId::default(), d);
        assert_eq!(p.deliveries(&SandboxId::default()).len(), 1);
    }
}
