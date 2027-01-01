#![allow(clippy::unwrap_used, clippy::expect_used)]

use base64::{engine::general_purpose::STANDARD, Engine};
use bytes::Bytes;
use mcle_runtime::{zip, Flavor, Invocation, Outcome, ProcessRuntime};
use serde_json::{json, Value};
use std::time::Duration;

fn have(bin: &str) -> bool {
    std::process::Command::new(bin)
        .arg("--version")
        .output()
        .is_ok()
}

fn inv(function: &str, runtime: &str, handler: &str, files: &[(&str, &str)]) -> Invocation {
    let files: Vec<(&str, &[u8])> = files.iter().map(|(n, c)| (*n, c.as_bytes())).collect();
    Invocation {
        function: function.into(),
        arn: format!("arn:aws:lambda:us-east-1:000000000000:function:{function}"),
        request_id: "11111111-2222-4333-8444-555555555555".into(),
        runtime: runtime.into(),
        handler: handler.into(),
        code: Bytes::from(zip::stored(&files)),
        timeout: Duration::from_secs(10),
        ..Default::default()
    }
}

fn body(o: &Outcome) -> Value {
    serde_json::from_slice(&o.payload).unwrap_or_else(|_| panic!("{:?}\n{}", o.payload, o.logs))
}

fn http(method: &str, route: &str, payload: &str) -> Bytes {
    Bytes::from(
        json!({"method": method, "path": format!("/{route}"), "route": route,
               "url": format!("http://localhost/{route}?name=q"), "query": {"name": "q"},
               "headers": {"Content-Type": "application/json"}, "body": STANDARD.encode(payload)})
        .to_string(),
    )
}

fn http_out(o: &Outcome) -> (u64, Value, String) {
    let v = body(o);
    let b = String::from_utf8(STANDARD.decode(v["body"].as_str().unwrap()).unwrap()).unwrap();
    (v["status"].as_u64().unwrap(), v["headers"].clone(), b)
}

#[tokio::test]
async fn python_lambda_warm_errors_and_timeouts() {
    if !have("python3") {
        return;
    }
    let rt = ProcessRuntime::default();
    let src = "import os, time\ncount = 0\ndef handler(event, ctx):\n    global count\n    count += 1\n    print('got', event)\n    if event.get('fail'):\n        raise ValueError('bad input')\n    if event.get('sleep'):\n        time.sleep(event['sleep'])\n    return {'n': count, 'env': os.environ.get('GREETING'), 'left': ctx.get_remaining_time_in_millis() > 0}\n";
    let mut i = inv("py", "python3.12", "app.handler", &[("app.py", src)]);
    i.env.insert("GREETING".into(), "hi".into());
    i.payload = Bytes::from_static(br#"{"a":1}"#);
    let o = rt.invoke(&i).await;
    assert_eq!(o.error, None, "{}", o.logs);
    assert_eq!(body(&o), json!({"n": 1, "env": "hi", "left": true}));
    assert!(o.logs.contains("got {'a': 1}"), "{}", o.logs);
    assert_eq!(body(&rt.invoke(&i).await)["n"], 2);

    i.payload = Bytes::from_static(br#"{"fail":true}"#);
    let o = rt.invoke(&i).await;
    assert_eq!(o.error.as_deref(), Some("ValueError"));
    assert_eq!(body(&o)["errorMessage"], "bad input");
    assert!(o.logs.contains("Traceback"));

    i.payload = Bytes::from_static(br#"{"sleep":5}"#);
    i.timeout = Duration::from_millis(500);
    let o = rt.invoke(&i).await;
    assert_eq!(o.error.as_deref(), Some("Sandbox.Timedout"));
    assert_eq!(
        body(&o)["errorMessage"],
        "Task timed out after 0.50 seconds"
    );

    i.timeout = Duration::from_secs(10);
    i.payload = Bytes::from_static(b"{}");
    assert_eq!(
        body(&rt.invoke(&i).await)["n"],
        1,
        "a timed-out worker is replaced"
    );

    let bad = inv(
        "py-bad",
        "python3.12",
        "missing.handler",
        &[("app.py", src)],
    );
    let o = rt.invoke(&bad).await;
    assert_eq!(o.error.as_deref(), Some("Runtime.ImportModuleError"));
}

#[tokio::test]
async fn a_slow_start_is_not_charged_to_the_timeout() {
    if !have("python3") {
        return;
    }
    let rt = ProcessRuntime::default();
    let src = "import time\ntime.sleep(1.5)\ndef handler(event, ctx):\n    return ctx.get_remaining_time_in_millis() > 800\n";
    let mut i = inv("py-slow", "python3.12", "app.handler", &[("app.py", src)]);
    i.payload = Bytes::from_static(b"{}");
    i.timeout = Duration::from_secs(1);
    let o = rt.invoke(&i).await;
    assert_eq!(o.error, None, "{}", o.logs);
    assert_eq!(body(&o), true);
}

#[tokio::test]
async fn node_lambda_async_callback_and_esm() {
    if !have("node") {
        return;
    }
    let rt = ProcessRuntime::default();
    let cjs = "exports.handler = async (event, ctx) => ({ echo: event.x, id: ctx.awsRequestId });\nexports.cb = (event, ctx, done) => setTimeout(() => done(null, 'late'), 5);\nexports.boom = async () => { throw new TypeError('nope'); };\n";
    let mut i = inv("node", "nodejs22.x", "index.handler", &[("index.js", cjs)]);
    i.payload = Bytes::from_static(br#"{"x":7}"#);
    let o = rt.invoke(&i).await;
    assert_eq!(o.error, None, "{}", o.logs);
    assert_eq!(
        body(&o),
        json!({"echo": 7, "id": "11111111-2222-4333-8444-555555555555"})
    );
    i.function = "node-cb".into();
    i.handler = "index.cb".into();
    assert_eq!(body(&rt.invoke(&i).await), json!("late"));
    i.function = "node-boom".into();
    i.handler = "index.boom".into();
    let o = rt.invoke(&i).await;
    assert_eq!(o.error.as_deref(), Some("TypeError"));

    let esm = inv(
        "node-esm",
        "nodejs22.x",
        "app.handler",
        &[("app.mjs", "export const handler = async () => 'esm';\n")],
    );
    assert_eq!(body(&rt.invoke(&esm).await), json!("esm"));
}

#[tokio::test]
async fn http_flavours_in_python() {
    if !have("python3") {
        return;
    }
    let rt = ProcessRuntime::default();
    let gcf = "import functions_framework\n@functions_framework.http\ndef hello(request):\n    return {'name': request.args.get('name'), 'body': request.get_json()}, 201\n";
    let mut i = inv("gcf-py", "python312", "", &[("main.py", gcf)]);
    i.flavor = Flavor::Gcf;
    i.env.insert("FUNCTION_TARGET".into(), "hello".into());
    i.payload = http("POST", "", r#"{"a":1}"#);
    let (status, headers, b) = http_out(&rt.invoke(&i).await);
    assert_eq!(
        (status, headers["Content-Type"].clone()),
        (201, json!("application/json"))
    );
    assert_eq!(
        serde_json::from_str::<Value>(&b).unwrap(),
        json!({"name": "q", "body": {"a": 1}})
    );

    let v2 = "import azure.functions as func\napp = func.FunctionApp(http_auth_level=func.AuthLevel.ANONYMOUS)\n@app.route(route='items/{id}', methods=['GET'])\ndef item(req: func.HttpRequest) -> func.HttpResponse:\n    return func.HttpResponse(f\"item {req.route_params['id']} {req.params.get('name')}\", status_code=200)\n";
    let v1 = "import azure.functions as func\ndef main(req: func.HttpRequest) -> func.HttpResponse:\n    return func.HttpResponse(req.get_body(), mimetype='application/json')\n";
    let fj = r#"{"scriptFile": "__init__.py", "bindings": [{"type": "httpTrigger", "direction": "in", "name": "req", "methods": ["post"]}, {"type": "http", "direction": "out", "name": "$return"}]}"#;
    let mut a = inv(
        "az-py",
        "python",
        "",
        &[
            ("function_app.py", v2),
            ("Echo/__init__.py", v1),
            ("Echo/function.json", fj),
        ],
    );
    a.flavor = Flavor::Azure;
    a.payload = http("GET", "items/42", "");
    assert_eq!(http_out(&rt.invoke(&a).await).2, "item 42 q");
    a.payload = http("POST", "Echo", r#"{"x":1}"#);
    assert_eq!(http_out(&rt.invoke(&a).await).2, r#"{"x":1}"#);
    a.payload = http("GET", "nothing", "");
    assert_eq!(http_out(&rt.invoke(&a).await).0, 404);

    let ow = "def main(params):\n    return {'statusCode': 200, 'body': {'hello': params.get('name')}}\n";
    let mut w = inv("ow-py", "python-3.11", "main", &[("__main__.py", ow)]);
    w.flavor = Flavor::OpenWhisk;
    w.env.insert("MCLE_SOURCE".into(), "__main__.py".into());
    w.payload = Bytes::from_static(br#"{"name":"ce"}"#);
    assert_eq!(
        body(&rt.invoke(&w).await),
        json!({"statusCode": 200, "body": {"hello": "ce"}})
    );
}

#[tokio::test]
async fn http_flavours_in_node() {
    if !have("node") {
        return;
    }
    let rt = ProcessRuntime::default();
    let gcf = "const functions = require('@google-cloud/functions-framework');\nfunctions.http('hello', (req, res) => { res.status(202).send({ name: req.query.name, body: req.body }); });\n";
    let mut i = inv("gcf-node", "nodejs22", "", &[("index.js", gcf)]);
    i.flavor = Flavor::Gcf;
    i.env.insert("FUNCTION_TARGET".into(), "hello".into());
    i.payload = http("POST", "", r#"{"a":2}"#);
    let (status, _, b) = http_out(&rt.invoke(&i).await);
    assert_eq!(status, 202);
    assert_eq!(
        serde_json::from_str::<Value>(&b).unwrap(),
        json!({"name": "q", "body": {"a": 2}})
    );

    let v4 = "const { app } = require('@azure/functions');\napp.http('greet', { methods: ['GET'], authLevel: 'anonymous', handler: async (request, context) => ({ jsonBody: { hi: request.query.get('name') } }) });\n";
    let v3 = "module.exports = async function (context, req) { context.res = { status: 201, body: { got: req.body } }; };\n";
    let fj = r#"{"bindings": [{"type": "httpTrigger", "direction": "in", "name": "req", "route": "legacy"}, {"type": "http", "direction": "out", "name": "res"}]}"#;
    let mut a = inv(
        "az-node",
        "node",
        "",
        &[
            ("package.json", r#"{"main": "src/functions/*.js"}"#),
            ("src/functions/greet.js", v4),
            ("Legacy/index.js", v3),
            ("Legacy/function.json", fj),
        ],
    );
    a.flavor = Flavor::Azure;
    a.payload = http("GET", "greet", "");
    assert_eq!(http_out(&rt.invoke(&a).await).2, r#"{"hi":"q"}"#);
    a.payload = http("POST", "legacy", r#"{"y":2}"#);
    let (status, _, b) = http_out(&rt.invoke(&a).await);
    assert_eq!((status, b.as_str()), (201, r#"{"got":{"y":2}}"#));

    let ow = "function main(params) { return { body: 'hi ' + params.name }; }\nmodule.exports.main = main;\n";
    let mut w = inv("ow-node", "nodejs-20", "main", &[("main.js", ow)]);
    w.flavor = Flavor::OpenWhisk;
    w.payload = Bytes::from_static(br#"{"name":"ce"}"#);
    assert_eq!(body(&rt.invoke(&w).await), json!({"body": "hi ce"}));
}

/// Cold starts share the shim and code directories, within a runtime and between runtimes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_cold_starts_see_whole_files() {
    if !have("python3") {
        return;
    }
    let names: Vec<String> = (0..200).map(|i| format!("m{i}.py")).collect();
    let mut files: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "X = 1\n")).collect();
    files.push((
        "app.py",
        "import m199\ndef handler(e, c):\n    return m199.X\n",
    ));
    for round in 0..3 {
        let runtimes: Vec<_> = (0..3)
            .map(|_| std::sync::Arc::new(ProcessRuntime::default()))
            .collect();
        let tasks: Vec<_> = (0..12)
            .map(|n| {
                let rt = runtimes[n % 3].clone();
                let mut i = inv(&format!("cold{n}"), "python3.12", "app.handler", &files);
                // A new digest each round, so every round unpacks again.
                i.env.insert("ROUND".into(), round.to_string());
                i.files = vec![(format!("round{round}"), Bytes::new())];
                tokio::spawn(async move { rt.invoke(&i).await })
            })
            .collect();
        for t in tasks {
            let o = t.await.unwrap();
            assert_eq!(o.error, None, "{:?}\n{}", o.payload, o.logs);
            assert_eq!(body(&o), json!(1));
        }
    }
}
