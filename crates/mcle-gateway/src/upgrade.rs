//! WebSocket upgrades (RFC 0015): the handshake goes through the same pipeline as any request,
//! and an accepted connection runs in a tracked task held to its limits.

mod framing;

use crate::pipeline::{execute, head_from_parts, render, Executed};
use crate::server::Gateway;
use bytes::Bytes;
use framing::{Handshake, Pending};
use http::request::Parts;
use http::{header, HeaderValue, Method, Response, StatusCode, Version};
use http_body_util::Full;
use mcle_sdk::io::RequestHead;
use mcle_sdk::{Clock, CloudError, Duplex, Message, SandboxId, Upgrade, UpgradeLimits};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use time::OffsetDateTime;
use tokio::sync::watch;
use tokio::time::{sleep, timeout};

/// Connections one emulator holds open at once.
const MAX_CONNECTIONS: usize = 1024;
/// How long the response may take to hand over the connection.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a peer that does not read may hold up one message.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// What a session gets to finish in after its connection is told to close.
const STOP_GRACE: Duration = Duration::from_secs(1);
const GOING_AWAY: u16 = 1001;
const TOO_BIG: u16 = 1009;

/// How often a waiting connection looks at the clock, which a test may move.
const TICK: Duration = Duration::from_millis(100);

/// When a connection last carried a frame, on the emulator's clock.
#[derive(Clone)]
pub(crate) struct Activity {
    clock: Arc<dyn Clock>,
    last: Arc<Mutex<OffsetDateTime>>,
}

impl Activity {
    fn new(clock: Arc<dyn Clock>) -> Self {
        let last = Arc::new(Mutex::new(clock.now()));
        Activity { clock, last }
    }

    pub(crate) fn touch(&self) {
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = self.clock.now();
    }

    fn last(&self) -> OffsetDateTime {
        *self.last.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The limits of one connection that depend on the time.
#[derive(Clone)]
struct Deadlines {
    activity: Activity,
    opened: OffsetDateTime,
    limits: UpgradeLimits,
}

impl Deadlines {
    fn new(activity: Activity, limits: UpgradeLimits) -> Self {
        activity.touch();
        let opened = activity.last();
        Deadlines {
            activity,
            opened,
            limits,
        }
    }

    fn passed(&self, since: OffsetDateTime, limit: Duration) -> bool {
        (self.activity.clock.now() - since).unsigned_abs() >= limit
            && self.activity.clock.now() > since
    }

    fn outlived(&self) -> bool {
        self.passed(self.opened, self.limits.lifetime)
    }

    fn expired(&self) -> bool {
        self.outlived() || self.passed(self.activity.last(), self.limits.idle)
    }
}

/// Resolves once `due` holds.
async fn when(due: impl Fn() -> bool) {
    while !due() {
        sleep(TICK).await;
    }
}

/// Rejects a handshake the framing could not accept.
pub(crate) fn check_handshake(headers: &[(String, String)]) -> Result<(), CloudError> {
    framing::check(headers)
}

/// Whether the request asks to become a WebSocket.
pub(crate) fn is_websocket(parts: &Parts) -> bool {
    let lists = |name: header::HeaderName, token: &str| {
        parts.headers.get_all(name).iter().any(|v| {
            v.to_str()
                .is_ok_and(|v| v.split(',').any(|t| t.trim().eq_ignore_ascii_case(token)))
        })
    };
    parts.method == Method::GET
        && parts.version == Version::HTTP_11
        && lists(header::UPGRADE, "websocket")
        && lists(header::CONNECTION, "upgrade")
}

struct Open {
    sandbox: Option<SandboxId>,
    stop: watch::Sender<bool>,
    /// While the handshake runs, the resets there had been when it began.
    since: Option<u64>,
}

#[derive(Default)]
struct Table {
    next: u64,
    open: HashMap<u64, Open>,
    /// Resets so far, and the number of the last one that covered each sandbox (`None`: all).
    resets: u64,
    reset_at: HashMap<Option<SandboxId>, u64>,
}

/// The open connections of a gateway.
pub(crate) struct Sessions {
    table: Mutex<Table>,
    count: watch::Sender<usize>,
    max: std::sync::atomic::AtomicUsize,
}

impl Default for Sessions {
    fn default() -> Self {
        Sessions {
            table: Mutex::default(),
            count: watch::Sender::new(0),
            max: MAX_CONNECTIONS.into(),
        }
    }
}

/// One connection's place in the table, given up when dropped.
struct Slot {
    gw: Arc<Gateway>,
    id: u64,
    resets: u64,
    stop: watch::Receiver<bool>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let sessions = &self.gw.sessions;
        let mut t = sessions.table();
        t.open.remove(&self.id);
        sessions.count.send_replace(t.open.len());
    }
}

impl Sessions {
    fn table(&self) -> std::sync::MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn set_max(&self, max: usize) {
        self.max.store(max, std::sync::atomic::Ordering::SeqCst);
    }

    pub(crate) fn len(&self) -> usize {
        *self.count.borrow()
    }

    /// Closes the connections of a sandbox, or all of them.
    pub(crate) fn close(&self, sandbox: Option<&SandboxId>) {
        let mut t = self.table();
        t.resets += 1;
        let at = t.resets;
        t.reset_at.insert(sandbox.cloned(), at);
        // Only a handshake in progress asks, and only about resets after it began.
        match t.open.values().filter_map(|o| o.since).min() {
            Some(oldest) => t.reset_at.retain(|_, at| *at > oldest),
            None => t.reset_at.clear(),
        }
        for open in t.open.values() {
            if sandbox.is_none() || open.sandbox.as_ref() == sandbox {
                open.stop.send_replace(true);
            }
        }
    }

    pub(crate) async fn drained(&self) {
        let _ = self.count.subscribe().wait_for(|n| *n == 0).await;
    }
}

fn reserve(gw: &Arc<Gateway>) -> Option<Slot> {
    let sessions = &gw.sessions;
    let mut t = sessions.table();
    if t.open.len() >= sessions.max.load(std::sync::atomic::Ordering::SeqCst) {
        return None;
    }
    t.next += 1;
    let (id, resets) = (t.next, t.resets);
    let (stop, receiver) = watch::channel(false);
    t.open.insert(
        id,
        Open {
            sandbox: None,
            stop,
            since: Some(resets),
        },
    );
    sessions.count.send_replace(t.open.len());
    Some(Slot {
        gw: gw.clone(),
        id,
        resets,
        stop: receiver,
    })
}

impl Slot {
    /// Files the connection under its sandbox. `false` when that sandbox was reset while the
    /// handshake ran.
    fn bind(&self, sandbox: &SandboxId) -> bool {
        let mut t = self.gw.sessions.table();
        let reset = [None, Some(sandbox.clone())]
            .iter()
            .any(|k| t.reset_at.get(k).is_some_and(|at| *at > self.resets));
        if let Some(open) = t.open.get_mut(&self.id) {
            open.sandbox = Some(sandbox.clone());
            open.since = None;
        }
        !reset
    }
}

pub(crate) async fn handle(
    gw: &Arc<Gateway>,
    parts: Parts,
    secure: bool,
    peer: std::net::IpAddr,
) -> Response<Full<Bytes>> {
    let head: RequestHead = head_from_parts(&parts);
    let Some(slot) = reserve(gw) else {
        return crate::internal::plain(429, "MCLE: too many open connections");
    };
    let mut accepted = None;
    let done = match execute(gw, head, Bytes::new(), secure, peer, Some(&mut accepted)).await {
        Executed::Unclaimed(message) => return crate::internal::plain(404, &message),
        Executed::Done(done) => done,
    };
    let Some(Upgrade {
        protocol,
        headers,
        limits,
        session,
    }) = accepted
    else {
        let mut response = render(*done);
        if response.status() == StatusCode::UPGRADE_REQUIRED {
            response.headers_mut().insert(
                header::SEC_WEBSOCKET_VERSION,
                HeaderValue::from_static(framing::VERSION),
            );
        }
        return response;
    };
    if !slot.bind(&done.ctx.sandbox) {
        return crate::internal::plain(503, "MCLE: state was reset during the handshake");
    }
    let activity = Activity::new(gw.host.clock.clone());
    let handshake = Handshake {
        protocol,
        headers,
        limits,
        activity: activity.clone(),
    };
    let (mut response, pending) = framing::accept(parts, handshake);
    let name = done.adapter.request_id_header();
    if let (Ok(name), Ok(value)) = (
        header::HeaderName::from_bytes(name.as_bytes()),
        done.ctx.request_id.parse(),
    ) {
        response.headers_mut().insert(name, value);
    }
    let shutdown = gw.stopping.subscribe();
    let deadlines = (activity, limits);
    tokio::spawn(run(slot, pending, deadlines, session, shutdown));
    response
}

async fn signalled(rx: &mut watch::Receiver<bool>) {
    // A dropped sender means the gateway is gone, which ends the connection too.
    let _ = rx.wait_for(|s| *s).await;
}

async fn run(
    slot: Slot,
    pending: Pending,
    (activity, limits): (Activity, UpgradeLimits),
    session: mcle_sdk::Session,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut stop = slot.stop.clone();
    let inner = tokio::select! {
        d = timeout(HANDSHAKE_TIMEOUT, pending) => d.ok().flatten(),
        () = signalled(&mut stop) => None,
        () = signalled(&mut shutdown) => None,
    };
    let Some(inner) = inner else { return };
    let deadlines = Deadlines::new(activity, limits);
    let duplex = Bounded {
        inner,
        deadlines: deadlines.clone(),
        stop: stop.clone(),
        shutdown: shutdown.clone(),
        closed: false,
        code: None,
    };
    // A session that does not notice its connection closing is dropped.
    tokio::select! {
        () = session(Box::new(duplex)) => {}
        () = async {
            tokio::select! {
                () = signalled(&mut stop) => {}
                () = signalled(&mut shutdown) => {}
                () = when(|| deadlines.outlived()) => {}
            }
            sleep(STOP_GRACE).await;
        } => {}
    }
}

/// Holds a connection to its limits and closes it on reset or shutdown.
struct Bounded {
    inner: Box<dyn Duplex>,
    deadlines: Deadlines,
    stop: watch::Receiver<bool>,
    shutdown: watch::Receiver<bool>,
    closed: bool,
    /// The code this side closed with.
    code: Option<u16>,
}

impl Bounded {
    fn expired(&self) -> bool {
        *self.stop.borrow() || *self.shutdown.borrow() || self.deadlines.expired()
    }

    async fn end(&mut self, code: u16) {
        if !self.closed {
            let _ = timeout(SEND_TIMEOUT, self.inner.close(code)).await;
            self.closed = true;
            self.code = Some(code);
        }
    }
}

#[async_trait::async_trait]
impl Duplex for Bounded {
    async fn recv(&mut self) -> Option<Message> {
        if self.closed {
            return None;
        }
        let max = self.deadlines.limits.max_message;
        let received = tokio::select! {
            biased;
            () = signalled(&mut self.stop) => Err(GOING_AWAY),
            () = signalled(&mut self.shutdown) => Err(GOING_AWAY),
            () = when(|| self.deadlines.expired()) => Err(GOING_AWAY),
            m = self.inner.recv() => match m {
                Some(m) if m.len() > max => Err(TOO_BIG),
                m => Ok(m),
            },
        };
        match received {
            Ok(Some(m)) => {
                self.deadlines.activity.touch();
                Some(m)
            }
            Ok(None) => {
                self.closed = true;
                None
            }
            Err(code) => {
                self.end(code).await;
                None
            }
        }
    }

    async fn send(&mut self, message: Message) -> Result<(), CloudError> {
        let gone = || CloudError::not_found("the connection is closed").with_status(410);
        if self.expired() {
            self.end(GOING_AWAY).await;
        }
        if self.closed {
            return Err(gone());
        }
        if !matches!(
            timeout(SEND_TIMEOUT, self.inner.send(message)).await,
            Ok(Ok(()))
        ) {
            self.closed = true;
            return Err(gone());
        }
        self.deadlines.activity.touch();
        Ok(())
    }

    async fn close(&mut self, code: u16) {
        self.end(code).await;
    }

    fn close_code(&self) -> Option<u16> {
        self.code.or_else(|| self.inner.close_code())
    }
}

#[cfg(test)]
mod tests;
