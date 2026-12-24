//! WebSocket APIs end to end over a real socket: the upgrade, the routes, the management API,
//! the limits and IAM.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_core::CoreOptions;
use mcle_gateway::GatewayConfig;
use mcle_sdk::IamMode;
use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const TEXT: u8 = 1;
const BINARY: u8 = 2;
const CONTINUATION: u8 = 0;
const CLOSE: u8 = 8;
const PING: u8 = 9;
const PONG: u8 = 10;

fn auth(key: &str, service: &str) -> String {
    format!("AWS4-HMAC-SHA256 Credential={key}/20260101/us-east-1/{service}/aws4_request, SignedHeaders=host, Signature=x")
}

async fn server(iam: IamMode, clock: &str) -> TestServer {
    let s = TestServer::start_with(
        CoreOptions {
            seed: 1,
            clock: clock.into(),
            ..Default::default()
        },
        GatewayConfig {
            iam,
            ..Default::default()
        },
        |host| {
            let a = mcle_cloud_aws::adapter(host);
            (
                vec![
                    mcle_svc_aws_apigatewayv2::facade(host, &*a),
                    mcle_svc_aws_executeapi::facade(host, &*a),
                    mcle_svc_aws_apigatewaymanagementapi::facade(host, &*a),
                    mcle_svc_aws_iam::facade(host, &*a),
                ],
                vec![a],
            )
        },
    )
    .await;
    for e in mcle_cloud_aws::evaluators(s.gateway().host()) {
        s.gateway().iam().register(e);
    }
    s
}

/// A WebSocket client of just enough of RFC 6455, able to send what a good one never would.
struct Ws(TcpStream);

struct Refused {
    status: u16,
    headers: String,
}

impl Ws {
    /// `host` picks the API; `extra` are further header lines.
    async fn open(s: &TestServer, host: &str, path: &str, extra: &str) -> Result<Ws, Refused> {
        let head = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n{extra}"
        );
        let head = if extra.contains("Sec-WebSocket-Version") {
            head
        } else {
            format!("{head}Sec-WebSocket-Version: 13\r\n")
        };
        let head = format!("{head}Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n");
        let addr = s.base.strip_prefix("http://").unwrap();
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(head.as_bytes()).await.unwrap();
        let mut got = Vec::new();
        while !got.ends_with(b"\r\n\r\n") {
            got.push(stream.read_u8().await.unwrap());
        }
        let headers = String::from_utf8(got).unwrap().to_ascii_lowercase();
        let status: u16 = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        if status != 101 {
            return Err(Refused { status, headers });
        }
        // The accept value of the key above (RFC 6455 §1.3).
        assert!(headers.contains("sec-websocket-accept: s3pplmbitxaq9kygzzhzrbk+xoo="));
        Ok(Ws(stream))
    }

    /// A frame's header declaring `length` bytes, followed by the masked payload.
    async fn frame_of(&mut self, fin: bool, opcode: u8, length: usize, payload: &[u8], mask: bool) {
        let mut f = vec![u8::from(fin) << 7 | opcode];
        let bit = u8::from(mask) << 7;
        if length < 126 {
            f.push(bit | length as u8);
        } else if length <= usize::from(u16::MAX) {
            f.push(bit | 126);
            f.extend((length as u16).to_be_bytes());
        } else {
            f.push(bit | 127);
            f.extend((length as u64).to_be_bytes());
        }
        if mask {
            let key = [1u8, 2, 3, 4];
            f.extend(key);
            f.extend(payload.iter().enumerate().map(|(i, b)| b ^ key[i % 4]));
        } else {
            f.extend(payload);
        }
        self.0.write_all(&f).await.unwrap();
    }

    async fn frame(&mut self, fin: bool, opcode: u8, payload: &[u8]) {
        self.frame_of(fin, opcode, payload.len(), payload, true)
            .await;
    }

    async fn text(&mut self, text: &str) {
        self.frame(true, TEXT, text.as_bytes()).await;
    }

    /// The next frame from the server, which never fragments or masks here.
    async fn read(&mut self) -> (u8, Vec<u8>) {
        tokio::time::timeout(Duration::from_secs(10), async {
            let first = self.0.read_u8().await.unwrap();
            let length = match self.0.read_u8().await.unwrap() {
                126 => u64::from(self.0.read_u16().await.unwrap()),
                127 => self.0.read_u64().await.unwrap(),
                n => u64::from(n),
            };
            let mut payload = vec![0; usize::try_from(length).unwrap()];
            self.0.read_exact(&mut payload).await.unwrap();
            (first & 0x0f, payload)
        })
        .await
        .expect("no frame from the server")
    }

    async fn read_text(&mut self) -> String {
        let (opcode, payload) = self.read().await;
        assert_eq!(opcode, TEXT, "{payload:?}");
        String::from_utf8(payload).unwrap()
    }

    /// The close code the server sends next.
    async fn closed(&mut self) -> u16 {
        let (opcode, payload) = self.read().await;
        assert_eq!(opcode, CLOSE, "{payload:?}");
        u16::from_be_bytes([payload[0], payload[1]])
    }

    /// Sends a message and waits for its answer: the connection is then established.
    async fn round_trip(&mut self, text: &str) -> String {
        self.text(text).await;
        self.read_text().await
    }
}

/// An HTTP backend that answers every request with `answer:` and the request body.
async fn backend() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut got = Vec::new();
                let mut buf = [0u8; 4096];
                let body = loop {
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    got.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&got).into_owned();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else {
                        continue;
                    };
                    let length = head
                        .lines()
                        .filter_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(str::to_string)
                        })
                        .find_map(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if body.len() >= length || n == 0 {
                        break body.to_string();
                    }
                };
                let answer = format!("answer:{body}");
                let reply = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
                    answer.len()
                );
                let _ = stream.write_all(reply.as_bytes()).await;
            });
        }
    });
    url
}

async fn control(s: &TestServer, method: &str, path: &str, body: &Value) -> Value {
    let auth = auth("AKIDEXAMPLE", "apigateway");
    let r = s
        .json(method, path, &[("authorization", &auth)], body)
        .await;
    assert!(r.status < 300, "{method} {path}: {} {}", r.status, r.text());
    r.json()
}

struct Api {
    id: String,
    host: String,
}

impl Api {
    /// A WebSocket API whose `$default` route answers from an HTTP backend and whose `quiet`
    /// route answers nothing, deployed to `prod`. `connect` adds to the `$connect` route and
    /// `status` is what its MOCK integration answers.
    async fn new(s: &TestServer, connect: Value, status: u16) -> Api {
        let api = control(
            s,
            "POST",
            "/v2/apis",
            &json!({"name": "ws", "protocolType": "WEBSOCKET",
                    "routeSelectionExpression": "$request.body.action"}),
        )
        .await;
        assert!(api["apiEndpoint"].as_str().unwrap().starts_with("ws://"));
        let id = api["apiId"].as_str().unwrap().to_string();
        let base = format!("/v2/apis/{id}");
        let integration = |body: Value| {
            let base = base.clone();
            async move {
                let v = control(s, "POST", &format!("{base}/integrations"), &body).await;
                format!("integrations/{}", v["integrationId"].as_str().unwrap())
            }
        };
        let mock = integration(json!({"integrationType": "MOCK",
            "requestTemplates": {"200": format!("{{\"statusCode\": {status}}}")}}))
        .await;
        let http = integration(json!({"integrationType": "HTTP_PROXY",
            "integrationUri": backend().await}))
        .await;
        let mut first = json!({"routeKey": "$connect", "target": mock});
        for (k, v) in connect.as_object().into_iter().flatten() {
            first[k] = v.clone();
        }
        control(s, "POST", &format!("{base}/routes"), &first).await;
        let default = control(
            s,
            "POST",
            &format!("{base}/routes"),
            &json!({"routeKey": "$default", "target": http,
                    "routeResponseSelectionExpression": "$default"}),
        )
        .await;
        let route = default["routeId"].as_str().unwrap();
        control(
            s,
            "POST",
            &format!("{base}/routes/{route}/routeresponses"),
            &json!({"routeResponseKey": "$default"}),
        )
        .await;
        let dead = integration(json!({"integrationType": "HTTP_PROXY",
            "integrationUri": "http://127.0.0.1:1/"}))
        .await;
        for (key, target) in [("quiet", &http), ("whoami", &dead)] {
            control(
                s,
                "POST",
                &format!("{base}/routes"),
                &json!({"routeKey": key, "target": target}),
            )
            .await;
        }
        control(
            s,
            "POST",
            &format!("{base}/stages"),
            &json!({"stageName": "prod"}),
        )
        .await;
        control(
            s,
            "POST",
            &format!("{base}/deployments"),
            &json!({"stageName": "prod"}),
        )
        .await;
        Api {
            host: format!("{id}.execute-api.localhost"),
            id,
        }
    }

    async fn open(&self, s: &TestServer) -> Ws {
        match Ws::open(s, &self.host, "/prod", "").await {
            Ok(ws) => ws,
            Err(r) => panic!("refused: {}", r.status),
        }
    }

    fn connections(&self, id: &str) -> String {
        // Connection ids end in `=`, which SDKs percent-encode.
        format!(
            "/_aws-exec/{}/prod/@connections/{}",
            self.host,
            id.replace('=', "%3D")
        )
    }

    async fn manage(
        &self,
        s: &TestServer,
        key: &str,
        method: &str,
        id: &str,
        body: &str,
    ) -> TestResponse {
        let auth = auth(key, "execute-api");
        s.request(
            method,
            &self.connections(id),
            &[("authorization", &auth)],
            body.to_string(),
        )
        .await
    }
}

/// The connection id, from the error message a route with a dead backend answers.
async fn connection_id(ws: &mut Ws) -> String {
    let answer: Value =
        serde_json::from_str(&ws.round_trip(r#"{"action":"whoami"}"#).await).unwrap();
    assert_eq!(answer["message"], "Internal server error");
    answer["connectionId"].as_str().unwrap().to_string()
}

async fn drained(s: &TestServer) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while s.gateway().open_connections() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("connections stayed open");
}

#[tokio::test]
async fn messages_are_routed_and_the_management_api_reaches_the_connection() {
    let s = server(IamMode::Audit, "real").await;
    let api = Api::new(&s, json!({}), 200).await;
    let mut ws = api.open(&s).await;
    assert_eq!(ws.round_trip("hello").await, "answer:hello");
    // `quiet` has no route response, so nothing comes back before the next answer.
    ws.text(r#"{"action":"quiet"}"#).await;
    assert_eq!(
        ws.round_trip(r#"{"action":"$connect"}"#).await,
        r#"answer:{"action":"$connect"}"#
    );

    ws.frame(true, PING, b"p").await;
    assert_eq!(ws.read().await, (PONG, b"p".to_vec()));
    // A message in two frames with a ping between them is one message.
    ws.frame(false, TEXT, b"two ").await;
    ws.frame(true, PING, b"q").await;
    ws.frame(true, CONTINUATION, b"parts").await;
    assert_eq!(ws.read().await, (PONG, b"q".to_vec()));
    assert_eq!(ws.read_text().await, "answer:two parts");

    let id = connection_id(&mut ws).await;
    let r = api.manage(&s, "AKIDEXAMPLE", "POST", &id, "pushed").await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(ws.read_text().await, "pushed");
    let got = api.manage(&s, "AKIDEXAMPLE", "GET", &id, "").await.json();
    assert_eq!(got["identity"]["sourceIp"], "127.0.0.1");
    assert!(got["connectedAt"].is_string() && got["lastActiveAt"].is_string());
    let big = "x".repeat(128 * 1024 + 1);
    let r = api.manage(&s, "AKIDEXAMPLE", "POST", &id, &big).await;
    assert_eq!(r.status, 413, "{}", r.text());
    // The path form with no stage, or another stage, names nothing.
    let r = api
        .manage(&s, "AKIDEXAMPLE", "GET", "AAAAAAAAAAAAAAA=", "")
        .await;
    assert_eq!(r.status, 410, "{}", r.text());
    let other = format!("/_aws-exec/{}/dev/@connections/{id}", api.host);
    let execute = auth("AKIDEXAMPLE", "execute-api");
    let r = s
        .request("GET", &other, &[("authorization", &execute)], "")
        .await;
    assert_eq!(r.status, 403, "{}", r.text());
    let direct = format!("/@connections/{id}?mcle-api-id={}&mcle-stage=prod", api.id);
    let r = s
        .request("GET", &direct, &[("authorization", &execute)], "")
        .await;
    assert_eq!(r.status, 403, "{}", r.text());

    let r = api.manage(&s, "AKIDEXAMPLE", "DELETE", &id, "").await;
    assert_eq!(r.status, 204, "{}", r.text());
    assert_eq!(ws.closed().await, 1000);
    for method in ["GET", "POST", "DELETE"] {
        let r = api.manage(&s, "AKIDEXAMPLE", method, &id, "x").await;
        assert_eq!(r.status, 410, "{method}: {}", r.text());
    }
    ws.frame(true, CLOSE, &1000u16.to_be_bytes()).await;
    drained(&s).await;
}

#[tokio::test]
async fn a_client_close_is_echoed_and_frees_the_connection() {
    let s = server(IamMode::Audit, "real").await;
    let api = Api::new(&s, json!({}), 200).await;
    let mut ws = api.open(&s).await;
    let id = connection_id(&mut ws).await;
    ws.frame(true, CLOSE, &4000u16.to_be_bytes()).await;
    assert_eq!(ws.closed().await, 4000);
    drained(&s).await;
    let r = api.manage(&s, "AKIDEXAMPLE", "GET", &id, "").await;
    assert_eq!(r.status, 410, "{}", r.text());
}

#[tokio::test]
async fn a_refused_upgrade_answers_its_own_status() {
    let s = server(IamMode::Audit, "real").await;
    let status = |r: Result<Ws, Refused>| r.err().expect("accepted");
    for refusal in [401, 403, 429, 500] {
        let api = Api::new(&s, json!({}), refusal).await;
        assert_eq!(
            status(Ws::open(&s, &api.host, "/prod", "").await).status,
            refusal
        );
    }
    let api = Api::new(&s, json!({}), 200).await;
    for path in ["/", "/dev", "/prod/more"] {
        assert_eq!(
            status(Ws::open(&s, &api.host, path, "").await).status,
            403,
            "{path}"
        );
    }
    let old = status(Ws::open(&s, &api.host, "/prod", "Sec-WebSocket-Version: 8\r\n").await);
    assert_eq!(old.status, 426);
    assert!(old.headers.contains("sec-websocket-version: 13"));
    let unknown = status(Ws::open(&s, "nothing.execute-api.localhost", "/prod", "").await);
    assert_eq!(unknown.status, 403);
    // Without an upgrade the API answers nothing but a refusal.
    let r = s.request("GET", "/prod", &[("host", &api.host)], "").await;
    assert_eq!(r.status, 403, "{}", r.text());
    assert_eq!(s.gateway().open_connections(), 0);
}

#[tokio::test]
async fn bad_frames_close_the_connection_with_their_codes() {
    let s = server(IamMode::Audit, "real").await;
    let api = Api::new(&s, json!({}), 200).await;

    // A frame declaring more than 32 KB is refused from its header alone.
    let mut ws = api.open(&s).await;
    ws.frame_of(true, TEXT, 32 * 1024 + 1, b"", true).await;
    assert_eq!(ws.closed().await, 1009);
    let mut ws = api.open(&s).await;
    ws.frame_of(true, TEXT, 1 << 40, b"", true).await;
    assert_eq!(ws.closed().await, 1009);

    // 32 KB frames are fine; a message of them over 128 KB is not.
    let frame = vec![b'a'; 32 * 1024];
    let mut ws = api.open(&s).await;
    ws.frame(false, TEXT, &frame).await;
    ws.frame(true, CONTINUATION, &frame).await;
    assert_eq!(
        ws.read_text().await.len(),
        "answer:".len() + 2 * frame.len()
    );
    ws.frame(false, TEXT, &frame).await;
    for _ in 0..3 {
        ws.frame(false, CONTINUATION, &frame).await;
    }
    ws.frame(true, CONTINUATION, b"a").await;
    assert_eq!(ws.closed().await, 1009);

    for (opcode, payload, mask, code) in [
        (TEXT, &b"plain"[..], false, 1002),
        (3, b"reserved", true, 1002),
        (CONTINUATION, b"nothing to continue", true, 1002),
        (TEXT, &[0xff, 0xfe], true, 1007),
    ] {
        let mut ws = api.open(&s).await;
        ws.frame_of(true, opcode, payload.len(), payload, mask)
            .await;
        assert_eq!(ws.closed().await, code, "opcode {opcode}");
    }
    drained(&s).await;
}

async fn advance(s: &TestServer, minutes: u64) {
    let r = s
        .json(
            "POST",
            "/_mcle/clock/advance",
            &[],
            &json!({"ms": minutes * 60_000}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
}

#[tokio::test]
async fn idle_and_old_connections_close_on_the_emulators_clock() {
    let s = server(IamMode::Audit, "fixed:2026-01-01T00:00:00Z").await;
    let api = Api::new(&s, json!({}), 200).await;

    let mut idle = api.open(&s).await;
    assert_eq!(idle.round_trip("a").await, "answer:a");
    advance(&s, 11).await;
    assert_eq!(idle.closed().await, 1001);

    // Pings count as traffic, and even a busy connection ends after two hours.
    let mut busy = api.open(&s).await;
    for _ in 0..13 {
        advance(&s, 9).await;
        busy.frame(true, PING, b"").await;
        assert_eq!(busy.read().await.0, PONG);
    }
    advance(&s, 3).await;
    assert_eq!(busy.closed().await, 1001);
}

#[tokio::test]
async fn reset_and_shutdown_close_the_connections() {
    let s = server(IamMode::Audit, "real").await;
    let api = Api::new(&s, json!({}), 200).await;

    let mut ws = api.open(&s).await;
    assert_eq!(ws.round_trip("a").await, "answer:a");
    // Another sandbox's reset leaves it alone.
    s.request("POST", "/_mcle/reset?sandbox=other", &[], "")
        .await;
    assert_eq!(ws.round_trip("b").await, "answer:b");
    s.request("POST", "/_mcle/reset?sandbox=default", &[], "")
        .await;
    assert_eq!(ws.closed().await, 1001);
    ws.frame(true, CLOSE, &1001u16.to_be_bytes()).await;
    drained(&s).await;

    let api = Api::new(&s, json!({}), 200).await;
    let mut ws = api.open(&s).await;
    assert_eq!(ws.round_trip("a").await, "answer:a");
    let gateway = s.gateway().clone();
    let stopping = tokio::spawn(s.stop());
    assert_eq!(ws.closed().await, 1001);
    ws.frame(true, CLOSE, &1001u16.to_be_bytes()).await;
    stopping.await.unwrap();
    assert_eq!(gateway.open_connections(), 0);
}

#[tokio::test]
async fn the_number_of_connections_is_bounded() {
    let s = server(IamMode::Audit, "real").await;
    let api = Api::new(&s, json!({}), 200).await;
    s.gateway().set_max_connections(1);
    let mut first = api.open(&s).await;
    assert_eq!(first.round_trip("a").await, "answer:a");
    let second = Ws::open(&s, &api.host, "/prod", "").await;
    assert_eq!(second.err().expect("accepted").status, 429);
    first.frame(true, CLOSE, &1000u16.to_be_bytes()).await;
    drained(&s).await;
    api.open(&s).await;
}

/// An IAM user with `statements`, and its access key id.
async fn user(s: &TestServer, name: &str, statements: Value) -> String {
    let root = auth("AKIDEXAMPLE", "iam");
    let policy = json!({"Version": "2012-10-17", "Statement": statements}).to_string();
    let encoded: String = policy.bytes().map(|b| format!("%{b:02X}")).collect();
    let mut key = String::new();
    for body in [
        format!("Action=CreateUser&UserName={name}"),
        format!("Action=PutUserPolicy&UserName={name}&PolicyName=p&PolicyDocument={encoded}"),
        format!("Action=CreateAccessKey&UserName={name}"),
    ] {
        let r = s
            .request(
                "POST",
                "/",
                &[
                    ("authorization", &root),
                    ("content-type", "application/x-www-form-urlencoded"),
                ],
                format!("{body}&Version=2010-05-08"),
            )
            .await;
        assert_eq!(r.status, 200, "{body}: {}", r.text());
        if let Some((_, rest)) = r.text().split_once("<AccessKeyId>") {
            key = rest.split('<').next().unwrap().to_string();
        }
    }
    key
}

fn allow(action: &str, resource: &str) -> Value {
    json!({"Effect": "Allow", "Action": action, "Resource": resource})
}

#[tokio::test]
async fn connect_under_aws_iam_needs_invoke_on_the_route_arn() {
    let s = server(IamMode::Enforce, "real").await;
    let api = Api::new(&s, json!({"authorizationType": "AWS_IAM"}), 200).await;
    let account = "000000000000";
    let route = format!(
        "arn:aws:execute-api:us-east-1:{account}:{}/prod/$connect",
        api.id
    );
    let sibling = format!(
        "arn:aws:execute-api:us-east-1:{account}:{}/dev/$connect",
        api.id
    );
    let allowed = user(&s, "allowed", json!([allow("execute-api:Invoke", &route)])).await;
    let other = user(&s, "other", json!([allow("execute-api:Invoke", &sibling)])).await;
    let denied = user(
        &s,
        "denied",
        json!([allow("execute-api:*", "*"),
               {"Effect": "Deny", "Action": "execute-api:Invoke", "Resource": route}]),
    )
    .await;
    let signed = |key: &str| format!("Authorization: {}\r\n", auth(key, "execute-api"));
    let ws = Ws::open(&s, &api.host, "/prod", &signed(&allowed)).await;
    assert!(ws.is_ok());
    for extra in [signed(&other), signed(&denied), String::new()] {
        let r = Ws::open(&s, &api.host, "/prod", &extra).await;
        assert_eq!(r.err().expect("accepted").status, 403, "{extra}");
    }
}

#[tokio::test]
async fn managing_a_connection_needs_manage_connections_on_its_arn() {
    let s = server(IamMode::Enforce, "real").await;
    let api = Api::new(&s, json!({}), 200).await;
    let mut ws = api.open(&s).await;
    let id = connection_id(&mut ws).await;
    let arn = |method: &str, id: &str| {
        format!(
            "arn:aws:execute-api:us-east-1:000000000000:{}/prod/{method}/@connections/{id}",
            api.id
        )
    };
    let action = "execute-api:ManageConnections";
    let allowed = user(&s, "allowed", json!([allow(action, &arn("POST", &id))])).await;
    let other = user(&s, "other", json!([allow(action, &arn("POST", "AAAA="))])).await;
    let denied = user(
        &s,
        "denied",
        json!([allow(action, "*"),
               {"Effect": "Deny", "Action": action, "Resource": arn("POST", "*")}]),
    )
    .await;
    let r = api.manage(&s, &allowed, "POST", &id, "ok").await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(ws.read_text().await, "ok");
    for (key, method) in [(&allowed, "DELETE"), (&other, "POST"), (&denied, "POST")] {
        let r = api.manage(&s, key, method, &id, "no").await;
        assert_eq!(r.status, 403, "{method}: {}", r.text());
    }
    // The deny covers only POST.
    let r = api.manage(&s, &denied, "GET", &id, "").await;
    assert_eq!(r.status, 200, "{}", r.text());
}
