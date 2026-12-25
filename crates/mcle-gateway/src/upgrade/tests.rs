use super::*;
use tokio::sync::mpsc;

/// The far end of an in-memory stream sees what was sent, then the close code.
#[derive(Debug, PartialEq)]
enum Seen {
    Message(Message),
    Close(u16),
}

struct Pipe {
    incoming: mpsc::Receiver<Message>,
    outgoing: mpsc::Sender<Seen>,
}

#[async_trait::async_trait]
impl Duplex for Pipe {
    async fn recv(&mut self) -> Option<Message> {
        self.incoming.recv().await
    }
    async fn send(&mut self, message: Message) -> Result<(), CloudError> {
        self.outgoing
            .send(Seen::Message(message))
            .await
            .map_err(|_| CloudError::internal("closed"))
    }
    async fn close(&mut self, code: u16) {
        let _ = self.outgoing.send(Seen::Close(code)).await;
    }
}

/// A clock that only the test moves.
struct Manual(Mutex<OffsetDateTime>);

impl Clock for Manual {
    fn now(&self) -> OffsetDateTime {
        *self.0.lock().unwrap()
    }
    fn advance(&self, by: time::Duration) {
        *self.0.lock().unwrap() += by;
    }
}

struct Held {
    duplex: Bounded,
    client: mpsc::Sender<Message>,
    seen: mpsc::Receiver<Seen>,
    stop: watch::Sender<bool>,
    shutdown: watch::Sender<bool>,
    clock: Arc<Manual>,
}

impl Held {
    fn advance(&self, seconds: i64) {
        self.clock.advance(time::Duration::seconds(seconds));
    }
}

fn held(limits: UpgradeLimits) -> Held {
    let (client, incoming) = mpsc::channel(8);
    let (outgoing, seen) = mpsc::channel(1);
    let (stop, stopped) = watch::channel(false);
    let (shutdown, down) = watch::channel(false);
    let clock = Arc::new(Manual(Mutex::new(OffsetDateTime::UNIX_EPOCH)));
    let duplex = Bounded {
        inner: Box::new(Pipe { incoming, outgoing }),
        deadlines: Deadlines::new(Activity::new(clock.clone()), limits),
        stop: stopped,
        shutdown: down,
        closed: false,
        code: None,
    };
    Held {
        duplex,
        client,
        seen,
        stop,
        shutdown,
        clock,
    }
}

fn limits() -> UpgradeLimits {
    UpgradeLimits {
        max_frame: 4,
        max_message: 8,
        idle: Duration::from_secs(600),
        lifetime: Duration::from_secs(7200),
    }
}

fn text(s: &str) -> Message {
    Message::Text(s.into())
}

#[tokio::test(start_paused = true)]
async fn an_idle_connection_closes_and_traffic_keeps_it_open() {
    let mut h = held(limits());
    for _ in 0..3 {
        h.advance(599);
        h.client.send(text("ping")).await.unwrap();
        assert_eq!(h.duplex.recv().await, Some(text("ping")));
    }
    h.advance(600);
    assert_eq!(h.duplex.recv().await, None);
    assert_eq!(h.duplex.close_code(), Some(GOING_AWAY));
    assert_eq!(h.seen.recv().await, Some(Seen::Close(GOING_AWAY)));
    assert!(h.duplex.send(text("late")).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn a_busy_connection_ends_after_its_lifetime() {
    let mut h = held(limits());
    for _ in 0..23 {
        h.advance(300);
        h.duplex.send(text("tick")).await.unwrap();
        assert_eq!(h.seen.recv().await, Some(Seen::Message(text("tick"))));
    }
    h.advance(300);
    assert!(h.duplex.send(text("tick")).await.is_err());
    assert_eq!(h.seen.recv().await, Some(Seen::Close(GOING_AWAY)));
}

#[tokio::test]
async fn an_oversized_message_closes_the_connection() {
    let mut h = held(limits());
    h.client.send(text("12345678")).await.unwrap();
    assert_eq!(h.duplex.recv().await, Some(text("12345678")));
    h.client.send(text("123456789")).await.unwrap();
    assert_eq!(h.duplex.recv().await, None);
    assert_eq!(h.seen.recv().await, Some(Seen::Close(TOO_BIG)));
}

#[tokio::test]
async fn reset_and_shutdown_close_a_waiting_connection() {
    for reset in [true, false] {
        let mut h = held(limits());
        let signal = if reset { &h.stop } else { &h.shutdown };
        signal.send_replace(true);
        assert_eq!(h.duplex.recv().await, None);
        assert_eq!(h.seen.recv().await, Some(Seen::Close(GOING_AWAY)));
    }
}

#[tokio::test(start_paused = true)]
async fn a_peer_that_does_not_read_is_dropped() {
    let mut h = held(limits());
    h.duplex.send(text("one")).await.unwrap();
    // The pipe holds one message, so the next one waits for a reader that never comes.
    assert!(h.duplex.send(text("two")).await.is_err());
    assert_eq!(h.duplex.recv().await, None);
}

#[test]
fn a_handshake_needs_version_13_and_a_16_byte_key() {
    let headers = |version: &str, key: &str| {
        vec![
            ("sec-websocket-version".to_string(), version.to_string()),
            ("sec-websocket-key".to_string(), key.to_string()),
        ]
    };
    let good = "dGhlIHNhbXBsZSBub25jZQ==";
    assert!(check_handshake(&headers("13", good)).is_ok());
    assert_eq!(
        check_handshake(&headers("8", good))
            .unwrap_err()
            .http_status,
        426
    );
    for key in ["", "c2hvcnQ=", "not base64!"] {
        assert_eq!(
            check_handshake(&headers("13", key))
                .unwrap_err()
                .http_status,
            400
        );
    }
}

#[test]
fn only_a_websocket_upgrade_is_taken() {
    let parts = |headers: &[(&str, &str)], method: &str| {
        let mut b = http::Request::builder().method(method).uri("/");
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        b.body(()).unwrap().into_parts().0
    };
    let both = [
        ("connection", "keep-alive, Upgrade"),
        ("upgrade", "WebSocket"),
    ];
    assert!(is_websocket(&parts(&both, "GET")));
    assert!(!is_websocket(&parts(&both, "POST")));
    assert!(!is_websocket(&parts(&both[..1], "GET")));
    assert!(!is_websocket(&parts(&both[1..], "GET")));
    let h2c = [("connection", "Upgrade"), ("upgrade", "h2c")];
    assert!(!is_websocket(&parts(&h2c, "GET")));
}
