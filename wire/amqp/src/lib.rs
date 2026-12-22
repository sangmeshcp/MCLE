//! AMQP 1.0 server for Event Hubs clients. Event hubs are logs keyed `kafka/{hub}`, shared with
//! the Kafka server.

mod eventhubs;
mod inspect;
mod pad;
mod servicebus;

use fe2o3_amqp::acceptor::sasl_acceptor::SaslServerFrame;
use fe2o3_amqp::acceptor::{
    ConnectionAcceptor, LinkAcceptor, LinkEndpoint, ListenerConnectionHandle,
    ListenerSessionHandle, SaslAcceptor, SessionAcceptor,
};
use fe2o3_amqp::link::{Receiver, Sender};
use fe2o3_amqp_types::definitions::{AmqpError, ErrorCondition};
use fe2o3_amqp_types::messaging::{ApplicationProperties, Body, Message, MessageId, Properties};
use fe2o3_amqp_types::primitives::{Array, SimpleValue, Symbol, Value};
use fe2o3_amqp_types::sasl::{SaslCode, SaslInit, SaslOutcome, SaslResponse};
use mcle_sdk::{Host, SandboxId, WireServer};
use pad::{Padded, Sniff};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, Notify};

/// Maps a credential name (a SASL user or SAS key name) to a sandbox.
pub type Resolver = Arc<dyn Fn(&str) -> Option<SandboxId> + Send + Sync>;

pub struct AmqpServer {
    host: Host,
    resolve: Option<Resolver>,
    tls: Option<tokio_rustls::TlsAcceptor>,
}

impl AmqpServer {
    pub fn new(host: &Host) -> Self {
        AmqpServer {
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
impl WireServer for AmqpServer {
    fn inspector(&self) -> Option<&dyn mcle_sdk::Inspector> {
        Some(self)
    }

    fn name(&self) -> &'static str {
        "amqp"
    }

    fn default_port(&self) -> u16 {
        5672
    }

    async fn serve(&self, listener: std::net::TcpListener) -> Result<(), String> {
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let l = tokio::net::TcpListener::from_std(listener).map_err(|e| e.to_string())?;
        let broker = Arc::new(Broker {
            hubs: eventhubs::EventHubs::new(&self.host),
            bus: Arc::new(servicebus::ServiceBus::new(&self.host)),
            resolve: self.resolve.clone(),
            tls: self.tls.clone(),
        });
        loop {
            match l.accept().await {
                Ok((s, _)) => {
                    let b = broker.clone();
                    tokio::spawn(async move {
                        if let Err(e) = b.connection(s).await {
                            tracing::debug!(error = %e, "amqp connection closed");
                        }
                    });
                }
                Err(e) => {
                    tracing::warn!(error = %e, "amqp accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }
}

/// Accepts any SASL credentials and remembers the user name.
#[derive(Clone)]
struct AnyAuth(Arc<Mutex<Option<String>>>);

impl SaslAcceptor for AnyAuth {
    fn mechanisms(&self) -> Array<Symbol> {
        Array::from(vec![
            Symbol::from("PLAIN"),
            Symbol::from("ANONYMOUS"),
            Symbol::from("MSSBCBS"),
            Symbol::from("EXTERNAL"),
        ])
    }

    fn on_init(&mut self, init: SaslInit) -> SaslServerFrame {
        if init.mechanism.as_str() == "PLAIN" {
            if let Some(resp) = &init.initial_response {
                let parts: Vec<&[u8]> = resp.as_ref().split(|b| *b == 0).collect();
                if let (Some(user), Ok(mut slot)) = (parts.get(1), self.0.lock()) {
                    *slot = Some(String::from_utf8_lossy(user).to_string());
                }
            }
        }
        ok()
    }

    fn on_response(&mut self, _r: SaslResponse) -> SaslServerFrame {
        ok()
    }
}

fn ok() -> SaslServerFrame {
    SaslServerFrame::Outcome(SaslOutcome {
        code: SaslCode::Ok,
        additional_data: None,
    })
}

struct Broker {
    hubs: eventhubs::EventHubs,
    bus: Arc<servicebus::ServiceBus>,
    resolve: Option<Resolver>,
    tls: Option<tokio_rustls::TlsAcceptor>,
}

/// State shared by the sessions of one connection.
pub(crate) struct Conn {
    sandbox: Mutex<SandboxId>,
    /// Reply channels of request-response nodes (`$cbs`, `$management`), by address.
    replies: Mutex<HashMap<String, mpsc::Sender<Message<Body<Value>>>>>,
    attached: Notify,
    sniff: Sniff,
}

impl Conn {
    /// Whether the client attached link `name` with sender settle mode `settled`.
    pub(crate) fn presettled(&self, name: &str) -> bool {
        self.sniff.lock().is_ok_and(|s| s.presettled.contains(name))
    }

    pub(crate) fn sniff(&self) -> Sniff {
        self.sniff.clone()
    }

    /// Waits briefly for outcomes the client already sent to be applied, so a request that
    /// follows a settlement on another link observes it.
    pub(crate) async fn settlements_applied(&self) {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        while self.sniff.lock().is_ok_and(|s| s.settled < s.settling)
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    pub(crate) fn sandbox(&self) -> SandboxId {
        self.sandbox.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn is_service_bus(&self) -> bool {
        let s = self
            .sniff
            .lock()
            .map(|s| s.bytes.clone())
            .unwrap_or_default();
        let s = String::from_utf8_lossy(&s).to_ascii_lowercase();
        !s.contains("eventhub") && (s.contains("servicebus") || s.contains("service-bus"))
    }

    async fn reply_channel(&self, addr: &str) -> Option<mpsc::Sender<Message<Body<Value>>>> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let notified = self.attached.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(tx) = self.replies.lock().ok()?.get(addr).cloned() {
                return Some(tx);
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return None;
            }
        }
    }
}

/// The node name in a link address, without any `amqp[s]://host[:port]/` prefix.
pub(crate) fn node(addr: &str) -> String {
    match addr.split_once("://") {
        Some((_, rest)) => rest.split_once('/').map_or("", |(_, p)| p).to_string(),
        None => addr.trim_start_matches('/').to_string(),
    }
}

impl Broker {
    async fn connection(self: Arc<Self>, s: TcpStream) -> std::io::Result<()> {
        let _ = s.set_nodelay(true);
        let mut first = [0u8; 1];
        if s.peek(&mut first).await? == 1 && first[0] == 0x16 {
            if let Some(tls) = self.tls.clone() {
                let t = tls.accept(s).await?;
                return self.open(t).await;
            }
        }
        self.open(s).await
    }

    async fn open<S>(self: Arc<Self>, mut s: S) -> std::io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + std::fmt::Debug + 'static,
    {
        let mut header = [0u8; 8];
        s.read_exact(&mut header).await?;
        let sniff: Sniff = Arc::default();
        let stream = Padded::new(s, header.to_vec(), sniff.clone());
        let user = Arc::new(Mutex::new(None));
        let accepted = if header[4] == 3 {
            ConnectionAcceptor::builder()
                .container_id("mcle")
                .sasl_acceptor(AnyAuth(user.clone()))
                .build()
                .accept(stream)
                .await
        } else {
            ConnectionAcceptor::new("mcle").accept(stream).await
        };
        let mut conn = accepted.map_err(|e| std::io::Error::other(format!("{e:?}")))?;
        let sandbox = user
            .lock()
            .ok()
            .and_then(|u| u.clone())
            .and_then(|u| self.resolve.as_ref().and_then(|r| r(&u)))
            .unwrap_or_default();
        let state = Arc::new(Conn {
            sandbox: Mutex::new(sandbox),
            replies: Mutex::new(HashMap::new()),
            attached: Notify::new(),
            sniff,
        });
        self.sessions(&mut conn, state).await;
        let _ = conn.close().await;
        Ok(())
    }

    async fn sessions(self: &Arc<Self>, conn: &mut ListenerConnectionHandle, state: Arc<Conn>) {
        let acceptor = SessionAcceptor::new();
        loop {
            match acceptor.accept(conn).await {
                Ok(session) => {
                    let b = self.clone();
                    let st = state.clone();
                    tokio::spawn(async move { b.links(session, st).await });
                }
                Err(e) => {
                    tracing::debug!(error = ?e, "amqp session acceptor stopped");
                    break;
                }
            }
        }
    }

    async fn links(self: Arc<Self>, mut session: ListenerSessionHandle, state: Arc<Conn>) {
        let acceptor = LinkAcceptor::new();
        loop {
            let link = match acceptor.accept(&mut session).await {
                Ok(l) => l,
                Err(e) => {
                    tracing::debug!(error = ?e, "amqp link acceptor stopped");
                    break;
                }
            };
            let b = self.clone();
            let st = state.clone();
            match link {
                LinkEndpoint::Receiver(r) => {
                    tokio::spawn(async move { b.incoming(r, st).await });
                }
                LinkEndpoint::Sender(s) => {
                    tokio::spawn(async move { b.outgoing(s, st).await });
                }
            }
        }
        let _ = session.end().await;
    }

    /// A link the client sends on.
    async fn incoming(self: Arc<Self>, mut r: Receiver, st: Arc<Conn>) {
        let addr = node(
            r.target()
                .as_ref()
                .and_then(|t| t.address.as_deref())
                .unwrap_or(""),
        );
        if is_request_node(&addr) {
            while let Ok(d) = r.recv::<Body<Value>>().await {
                let _ = r.accept(&d).await;
                let (_, msg) = d.into_parts();
                if st.is_service_bus() {
                    st.settlements_applied().await;
                }
                let reply = self.request(&addr, &msg, &st);
                if let Some(tx) = st.reply_channel(&addr).await {
                    let _ = tx.send(reply).await;
                }
            }
            let _ = r.close().await;
            return;
        }
        if st.is_service_bus() {
            self.bus.produce(r, &addr, &st).await;
            return;
        }
        self.hubs.produce(r, &addr, &st).await;
    }

    /// A link the client receives on.
    async fn outgoing(self: Arc<Self>, s: Sender, st: Arc<Conn>) {
        let addr = node(
            s.source()
                .as_ref()
                .and_then(|t| t.address.as_deref())
                .unwrap_or(""),
        );
        if is_request_node(&addr) {
            let (tx, mut rx) = mpsc::channel(16);
            if let Ok(mut m) = st.replies.lock() {
                m.insert(addr.clone(), tx);
            }
            st.attached.notify_waiters();
            let mut s = s;
            while let Some(msg) = rx.recv().await {
                if s.send_batchable(msg).await.is_err() {
                    break;
                }
            }
            let _ = s.close().await;
            return;
        }
        if st.is_service_bus() {
            let sessions = s
                .source()
                .as_ref()
                .and_then(|src| src.filter.as_ref())
                .is_some_and(|f| {
                    f.keys()
                        .any(|k| k.as_str() == "com.microsoft:session-filter")
                });
            if sessions {
                let _ = s.close_with_error(not_implemented()).await;
                return;
            }
            self.bus.consume(s, &addr, &st).await;
            return;
        }
        self.hubs.consume(s, &addr, &st).await;
    }

    fn request(&self, addr: &str, msg: &Message<Body<Value>>, st: &Conn) -> Message<Body<Value>> {
        let props = |k: &str| -> Option<String> {
            match msg.application_properties.as_ref()?.0.get(k)? {
                SimpleValue::String(s) => Some(s.clone()),
                SimpleValue::Symbol(s) => Some(s.as_str().to_string()),
                _ => None,
            }
        };
        let (code, desc, body) = if addr == "$cbs" {
            if let (Some(token), Some(r)) = (body_string(&msg.body), &self.resolve) {
                let key = token
                    .split('&')
                    .find_map(|kv| kv.strip_prefix("skn="))
                    .unwrap_or("");
                if let (Some(sb), Ok(mut slot)) = (r(key), st.sandbox.lock()) {
                    *slot = sb;
                }
            }
            (202, "Accepted".to_string(), Value::Null)
        } else if st.is_service_bus() && props("operation").as_deref() != Some("READ") {
            let body = match &msg.body {
                Body::Value(v) => v.0.clone(),
                _ => Value::Null,
            };
            match self
                .bus
                .management(&st.sandbox(), addr, props("operation").as_deref(), &body)
            {
                Ok(v) => (200, "OK".to_string(), v),
                Err((code, desc)) => (code, desc, Value::Null),
            }
        } else {
            match self.hubs.management(
                &st.sandbox(),
                props("operation").as_deref(),
                props("type").as_deref(),
                props("name").as_deref(),
                props("partition").as_deref(),
            ) {
                Ok(v) => (200, "OK".to_string(), v),
                Err((code, desc)) => (code, desc, Value::Null),
            }
        };
        let mut ap = ApplicationProperties::default();
        for (c, d) in [
            ("status-code", "status-description"),
            ("statusCode", "statusDescription"),
        ] {
            ap.0.insert(c.into(), SimpleValue::Int(code));
            ap.0.insert(d.into(), SimpleValue::String(desc.clone()));
        }
        let correlation = msg
            .properties
            .as_ref()
            .and_then(|p| p.message_id.clone().or_else(|| p.correlation_id.clone()));
        let properties = Properties {
            correlation_id: correlation,
            message_id: Some(MessageId::from(uuid_like())),
            ..Default::default()
        };
        Message::builder()
            .properties(properties)
            .application_properties(ap)
            .body(Body::Value(fe2o3_amqp_types::messaging::AmqpValue(body)))
            .build()
    }
}

fn uuid_like() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(1);
    format!("mcle-{}", N.fetch_add(1, Ordering::Relaxed))
}

fn body_string(b: &Body<Value>) -> Option<String> {
    match b {
        Body::Value(v) => match &v.0 {
            Value::String(s) => Some(s.clone()),
            _ => None,
        },
        _ => None,
    }
}

fn is_request_node(addr: &str) -> bool {
    addr == "$cbs" || addr == "$management" || addr.ends_with("/$management")
}

fn not_implemented() -> fe2o3_amqp_types::definitions::Error {
    fe2o3_amqp_types::definitions::Error::new(
        ErrorCondition::AmqpError(AmqpError::NotImplemented),
        Some("Service Bus sessions are not supported".to_string()),
        None,
    )
}
