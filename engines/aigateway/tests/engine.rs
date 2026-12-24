#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_engine_aigateway::{
    admin, AiEngine, ChatEvent, ChatRequest, Part, Role, StopReason, ToolChoice, ToolDef, Turn,
};
use mcle_sdk::{Host, SandboxId};
use serde_json::json;

fn host() -> Host {
    mcle_core::build_host(&mcle_core::CoreOptions::default()).unwrap()
}

fn ask(text: &str) -> ChatRequest {
    ChatRequest {
        model: "m".into(),
        turns: vec![Turn {
            role: Role::User,
            parts: vec![Part::Text(text.into())],
        }],
        ..ChatRequest::default()
    }
}

async fn reply(e: &AiEngine, r: ChatRequest) -> mcle_engine_aigateway::ChatResponse {
    let got = e.chat(&SandboxId::default(), r).await.unwrap();
    assert!(got.stubbed);
    AiEngine::collect(got.value).unwrap()
}

#[tokio::test]
async fn same_request_same_bytes_across_restarts() {
    let (a, b) = (AiEngine::new(&host()), AiEngine::new(&host()));
    let (x, y) = (reply(&a, ask("hello")).await, reply(&b, ask("hello")).await);
    assert_eq!(x, y);
    assert!(x.text().starts_with("stub:"), "{}", x.text());
    assert_eq!(x.text().len(), "stub:".len() + 16);
    assert_ne!(reply(&a, ask("other")).await.text(), x.text());

    let sb = SandboxId::default();
    let v = a.embed(&sb, "m", &["x".into()], 1024).await.unwrap().value;
    assert_eq!(
        v,
        b.embed(&sb, "m", &["x".into()], 1024).await.unwrap().value
    );
    assert_eq!(v[0].len(), 1024);
    let norm: f32 = v[0].iter().map(|n| n * n).sum();
    assert!((norm - 1.0).abs() < 1e-3, "{norm}");
}

#[tokio::test]
async fn limits_and_cuts() {
    let e = AiEngine::new(&host());
    let sb = SandboxId::default();
    let mut r = ask("hi");
    r.max_tokens = Some(2);
    let got = reply(&e, r).await;
    assert_eq!((got.text().len(), got.stop), (8, StopReason::MaxTokens));
    let mut r = ask("hi");
    r.stop = vec![":".into()];
    let got = reply(&e, r).await;
    assert_eq!(
        (got.text().as_str(), got.stop),
        ("stub", StopReason::StopSequence)
    );

    for bad in [
        ChatRequest {
            max_tokens: Some(u32::MAX),
            ..ask("hi")
        },
        ChatRequest {
            tool_choice: ToolChoice::Any,
            ..ask("hi")
        },
        ChatRequest {
            turns: vec![],
            ..ask("hi")
        },
    ] {
        assert!(e.chat(&sb, bad).await.is_err());
    }
    assert!(e.embed(&sb, "m", &["x".into()], 1 << 30).await.is_err());
    assert!(e
        .embed(&sb, "m", &vec!["x".into(); 2048], 3072)
        .await
        .is_err());

    let mut deep = json!(1);
    for _ in 0..200 {
        deep = json!([deep]);
    }
    let r = ChatRequest {
        response_schema: Some(deep),
        ..ask("hi")
    };
    assert!(e.chat(&sb, r).await.is_err());
}

#[tokio::test]
async fn tools_and_schemas() {
    let e = AiEngine::new(&host());
    let tool = ToolDef {
        name: "weather".into(),
        description: String::new(),
        schema: json!({"type": "object", "properties": {"city": {"type": "string"}},
                       "required": ["city"]}),
    };
    let mut r = ask("hi");
    r.tools = vec![tool.clone()];
    assert!(reply(&e, r.clone()).await.text().starts_with("stub:"));
    r.tool_choice = ToolChoice::Named("weather".into());
    let got = reply(&e, r).await;
    assert_eq!(got.stop, StopReason::ToolUse);
    assert!(
        matches!(&got.parts[..], [Part::ToolCall { name, arguments, .. }]
        if name == "weather" && *arguments == json!({"city": ""}))
    );
    let mut r = ask("hi");
    r.response_schema = Some(tool.schema);
    assert_eq!(reply(&e, r).await.text(), r#"{"city":""}"#);
}

#[tokio::test]
async fn scripted_rules() {
    let h = host();
    let e = AiEngine::new(&h);
    let sb = SandboxId::default();
    let post = |v: serde_json::Value| {
        admin(&h, "POST", &["rules"], &sb, v.to_string().as_bytes()).unwrap()
    };
    assert_eq!(
        post(json!({"reply": "yes", "tool_call": {"name": "x"}})).0,
        400
    );
    assert_eq!(post(json!({"nope": 1})).0, 400);
    assert_eq!(
        post(json!([
            {"contains": "weather", "reply": "sunny", "times": 1},
            {"model": "m*", "contains": "boom",
             "error": {"status": 429, "after_chunks": 1}, "reply": "abcdefghijklmnop"},
        ]))
        .0,
        200
    );
    assert_eq!(reply(&e, ask("the weather")).await.text(), "sunny");
    assert!(reply(&e, ask("the weather"))
        .await
        .text()
        .starts_with("stub:"));

    let events = e.chat(&sb, ask("boom")).await.unwrap().value;
    assert!(
        matches!(&events[..], [ChatEvent::Start, ChatEvent::Text(t), ChatEvent::Error(err)]
        if t == "abcdefgh" && err.http_status == 429)
    );
    assert!(AiEngine::collect(events).is_err());

    let calls = admin(&h, "GET", &["calls"], &sb, b"").unwrap().1;
    assert_eq!(calls["calls"].as_array().unwrap().len(), 3);
    for _ in 0..250 {
        reply(&e, ask("x")).await;
    }
    assert_eq!(AiEngine::calls(&h, &sb).len(), 200);
    let nested = "[".repeat(30_000);
    assert_eq!(
        admin(&h, "POST", &["rules"], &sb, nested.as_bytes())
            .unwrap()
            .0,
        400
    );
}

/// A server on loopback that answers every request with `response`.
async fn server(response: Vec<u8>) -> mcle_engine_aigateway::BackendUrl {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let response = response.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await;
                if response.is_empty() {
                    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                }
                let _ = socket.write_all(&response).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    mcle_engine_aigateway::BackendUrl::parse(&format!("http://127.0.0.1:{port}/v1")).unwrap()
}

fn http(status: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

#[tokio::test]
async fn a_failing_server_never_becomes_a_stub_reply() {
    use mcle_engine_aigateway::{Config, OpenAiCompatible};
    let h = host();
    let sb = SandboxId::default();
    let huge = format!("{{\"x\":\"{}\"}}", "a".repeat(5 * 1024 * 1024));
    let deep = format!("{}{}", "[".repeat(30_000), "]".repeat(30_000));
    for (response, status) in [
        (
            http("302 Found\r\nlocation: http://example.invalid/", ""),
            503,
        ),
        (http("500 Oops", "no"), 503),
        (http("429 Slow", "no"), 429),
        (http("200 OK", "not json"), 503),
        (http("200 OK", "{}"), 503),
        (http("200 OK", &huge), 503),
        (http("200 OK", &deep), 503),
        (Vec::new(), 503),
    ] {
        let backend = OpenAiCompatible::new(server(response).await, Config::default())
            .with_timeout(std::time::Duration::from_millis(500));
        let e = AiEngine::with_backend(&h, std::sync::Arc::new(backend), false);
        let err = e.chat(&sb, ask("hi")).await.unwrap_err();
        assert_eq!(err.http_status, status, "{err}");
    }
}

#[tokio::test]
async fn a_servers_answer_is_passed_on() {
    use mcle_engine_aigateway::{Config, OpenAiCompatible};
    let answer = serde_json::json!({
        "choices": [{"message": {"role": "assistant", "content": "from the server"},
                     "finish_reason": "length"}],
        "usage": {"prompt_tokens": 7, "completion_tokens": 3},
    });
    let url = server(http("200 OK", &answer.to_string())).await;
    let backend = OpenAiCompatible::new(url, Config::default());
    let e = AiEngine::with_backend(&host(), std::sync::Arc::new(backend), false);
    let got = e.chat(&SandboxId::default(), ask("hi")).await.unwrap();
    assert!(!got.stubbed);
    let r = AiEngine::collect(got.value).unwrap();
    assert_eq!(r.text(), "from the server");
    assert_eq!((r.stop, r.usage.input), (StopReason::MaxTokens, 7));
}
