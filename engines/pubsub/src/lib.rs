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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use time::OffsetDateTime;

const NS: &str = "push-deliveries";
/// Pushes not yet finished, keyed `owner/number`.
const PENDING_NS: &str = "push-pending";
/// Deliveries kept per sandbox for inspection.
const KEEP: usize = 200;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Pending {
    push: Push,
    retries: u32,
    backoff_ms: u64,
}

#[derive(Clone)]
pub struct Pusher {
    log: Store<Log>,
    pending: Store<Pending>,
    /// Prefix of this service's keys among the pending pushes.
    owner: &'static str,
    next: Arc<AtomicU64>,
    /// Raised when state is replaced; pushes started before then stop.
    generation: Arc<AtomicU64>,
    host: Host,
}

static LOG: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl Pusher {
    /// `owner` names the service, so that each resumes only its own pushes.
    pub fn new(host: &Host, owner: &'static str) -> Self {
        Pusher {
            log: Store::new(host.state.clone(), NS),
            pending: Store::new(host.state.clone(), PENDING_NS),
            owner,
            next: Arc::default(),
            generation: Arc::default(),
            host: host.clone(),
        }
    }

    /// Delivers in the background: a 2xx answer succeeds, anything else is retried. The push is
    /// kept in state until it finishes. Without a Tokio runtime nothing is sent.
    pub fn push(&self, sb: &SandboxId, p: Push, retry: Retry) {
        let pending = Pending {
            push: p,
            retries: retry.retries,
            backoff_ms: u64::try_from(retry.backoff.as_millis()).unwrap_or(u64::MAX),
        };
        // Not drawn from `host.ids`, so that pushing does not shift the ids a seed produces.
        let id = loop {
            let n = self.next.fetch_add(1, Ordering::Relaxed);
            let id = format!("{}/{n}", self.owner);
            match self.pending.insert_new(sb, &id, &pending) {
                Ok(true) => break id,
                Ok(false) => {}
                Err(_) => return,
            }
        };
        self.start(sb, id, pending);
    }

    /// Starts again the unfinished pushes of the state now loaded, stopping those of the state
    /// it replaced. Retries start over.
    pub fn restored(&self, sandboxes: &[SandboxId]) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        for sb in sandboxes {
            for (id, pending) in self.pending.list(sb, &format!("{}/", self.owner)) {
                self.start(sb, id, pending);
            }
        }
    }

    fn start(&self, sb: &SandboxId, id: String, pending: Pending) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let me = self.clone();
        let sb = sb.clone();
        let generation = self.generation.load(Ordering::SeqCst);
        rt.spawn(async move {
            let retry = Retry {
                retries: pending.retries,
                backoff: Duration::from_millis(pending.backoff_ms),
            };
            // A reset or a replaced state takes the record away, which ends the retries.
            let wanted = || {
                me.generation.load(Ordering::SeqCst) == generation
                    && me.pending.get(&sb, &id).as_ref() == Some(&pending)
            };
            let d = me.attempts(&pending.push, retry, &wanted).await;
            if wanted() {
                me.pending.delete(&sb, &id);
                me.record(&sb, d);
            }
        });
    }

    /// Delivers and waits for the outcome.
    pub async fn deliver(&self, p: &Push, retry: Retry) -> Delivery {
        self.attempts(p, retry, &|| true).await
    }

    /// Tries until one attempt succeeds, the retries run out or `wanted` turns false.
    async fn attempts(
        &self,
        p: &Push,
        retry: Retry,
        wanted: &(dyn Fn() -> bool + Sync),
    ) -> Delivery {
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
            if ok || attempts > retry.retries || !wanted() {
                return Delivery {
                    url: p.url.clone(),
                    attempts,
                    status,
                    delivered: ok,
                    finished: self.host.clock.now(),
                };
            }
            tokio::time::sleep(delay).await;
            delay = delay.saturating_mul(2);
            if !wanted() {
                return Delivery {
                    url: p.url.clone(),
                    attempts,
                    status,
                    delivered: false,
                    finished: self.host.clock.now(),
                };
            }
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
        let p = Pusher::new(&host(), "test");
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
        let p = Pusher::new(&host(), "test");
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
