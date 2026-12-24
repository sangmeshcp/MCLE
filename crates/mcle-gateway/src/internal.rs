use crate::pipeline::to_response;
use crate::server::Gateway;
use bytes::Bytes;
use http::Response;
use http_body_util::Full;
use mcle_core::coverage::{render, Strict};
use mcle_core::faults::FaultRule;
use mcle_sdk::io::RequestHead;
use mcle_sdk::util::parse_query;
use mcle_sdk::{Body, CloudId, IamMode, OpOutput, SandboxId};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::sync::Arc;

pub(crate) fn plain(status: u16, msg: &str) -> Response<Full<Bytes>> {
    to_response(
        OpOutput {
            status,
            headers: vec![],
            body: Body::Text {
                content_type: "text/plain; charset=utf-8".into(),
                data: format!("{msg}\n"),
            },
        },
        "",
        "",
    )
}

pub(crate) fn json_resp(status: u16, v: Value) -> Response<Full<Bytes>> {
    to_response(OpOutput::json_status(status, v), "", "")
}

pub fn info(gw: &Gateway, secure: bool) -> Value {
    let services: Vec<Value> = gw
        .plugins
        .services
        .iter()
        .map(|s| {
            let m = s.manifest();
            let mut levels = std::collections::BTreeMap::<String, u32>::new();
            for op in s.ops() {
                *levels.entry(op.level.to_string()).or_default() += 1;
            }
            json!({
                "cloud": m.cloud.as_str(),
                "service": m.name,
                "display": m.display,
                "tier": format!("{:?}", m.tier),
                "ops": s.ops().len(),
                "levels": levels,
            })
        })
        .collect();
    let ports = gw.ports.read().map(|p| p.clone()).unwrap_or_default();
    json!({
        "name": "mcle",
        "version": env!("CARGO_PKG_VERSION"),
        "sdk_version": mcle_sdk::SDK_VERSION,
        "public_base_url": gw.public_base(secure),
        "tls": gw.ca_pem().is_some(),
        "ports": ports,
        "clouds": gw.plugins.adapters.iter().map(|a| a.cloud().to_string()).collect::<Vec<_>>(),
        "services": services,
        "iam": gw.iam.mode(),
        "seed": gw.config.seed,
        "lro_delay_ms": gw.host.lro.delay_ms(),
    })
}

pub fn env(gw: &Gateway, cloud: Option<&str>, secure: bool) -> Vec<(String, String)> {
    let base = gw.public_base(secure);
    let mut out = vec![("MCLE_ENDPOINT".to_string(), base.clone())];
    for a in &gw.plugins.adapters {
        if cloud.is_none_or(|c| c == "all" || a.cloud().as_str() == c) {
            out.extend(a.env(&base));
        }
    }
    out
}

pub(crate) async fn handle(
    gw: &Arc<Gateway>,
    head: RequestHead,
    raw: Bytes,
    secure: bool,
) -> Response<Full<Bytes>> {
    let q = parse_query(&head.query);
    let qv = |k: &str| q.iter().find(|(kk, _)| kk == k).map(|(_, v)| v.as_str());
    let sandbox = head
        .header("x-mcle-sandbox")
        .or(qv("sandbox"))
        .map(|s| SandboxId(s.to_string()));
    let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let path = head.path.trim_end_matches('/');
    let segs: Vec<&str> = path
        .trim_start_matches("/_mcle")
        .trim_start_matches('/')
        .split('/')
        .collect();
    let m = head.method.as_str();
    match (m, segs.as_slice()) {
        ("GET", ["health"]) => json_resp(200, json!({"status": "ok"})),
        ("GET", ["ca.pem"]) => match gw.ca_pem() {
            Some(pem) => to_response(
                OpOutput {
                    status: 200,
                    headers: vec![],
                    body: Body::Text {
                        content_type: "application/x-pem-file".into(),
                        data: pem.to_string(),
                    },
                },
                "",
                "",
            ),
            None => plain(404, "TLS is disabled; start mcle without --no-tls"),
        },
        ("GET", ["ready"]) => {
            if gw.ready.load(Ordering::SeqCst) {
                json_resp(200, json!({"ready": true}))
            } else {
                json_resp(503, json!({"ready": false}))
            }
        }
        ("GET", ["info"]) => json_resp(200, info(gw, secure)),
        ("GET", ["env"]) => {
            let fmt = qv("format").unwrap_or("json");
            let vars = env(gw, qv("cloud"), secure);
            if fmt == "sh" {
                let s: String = vars
                    .iter()
                    .map(|(k, v)| format!("export {k}={v}\n"))
                    .collect();
                plain(200, s.trim_end())
            } else {
                json_resp(
                    200,
                    Value::Object(
                        vars.into_iter()
                            .map(|(k, v)| (k, Value::String(v)))
                            .collect(),
                    ),
                )
            }
        }
        ("POST", ["reset"]) => reset(gw, sandbox, qv("init")).await,
        ("POST", ["seed"]) => {
            let Some(p) = gw.provisioner.get() else {
                return plain(501, "this instance cannot seed");
            };
            let Ok(doc) = std::str::from_utf8(&raw) else {
                return plain(400, "the seed document is not UTF-8");
            };
            let sb = sandbox.unwrap_or_default();
            match p.seed(doc, &sb).await {
                Ok(()) => json_resp(200, json!({"seeded": sb.0})),
                Err(e) => plain(400, &e),
            }
        }
        ("GET", ["requests"]) => requests(gw, sandbox.unwrap_or_default(), &q),
        ("GET", ["messages"]) => crate::inspect::messages(gw, &sandbox.unwrap_or_default(), &q),
        ("GET", ["invocations"]) => {
            crate::inspect::invocations(gw, &sandbox.unwrap_or_default(), &q)
        }
        ("GET" | "DELETE", ["mailbox"]) => {
            crate::inspect::mailbox(gw, &sandbox.unwrap_or_default(), &q, m == "DELETE")
        }
        (_, ["ai", rest @ ..]) => {
            let sb = sandbox.unwrap_or_default();
            match mcle_engine_aigateway::admin(&gw.host, m, rest, &sb, &raw) {
                Some((status, v)) => json_resp(status, v),
                None => plain(404, "no such endpoint"),
            }
        }
        ("GET", ["state", "export"]) => match gw.export_snapshot() {
            Ok(v) => json_resp(200, v),
            Err(e) => plain(500, &e.to_string()),
        },
        ("POST", ["state", "import"]) => match gw.import_snapshot(body) {
            Ok(n) => json_resp(200, json!({"imported_partitions": n})),
            Err(e) => plain(400, &e.to_string()),
        },
        ("GET", ["lro", id]) => {
            let sb = sandbox.unwrap_or_default();
            let Some(op) = gw.host.lro.get(&sb, id) else {
                return plain(404, "no such operation");
            };
            let cloud = qv("cloud")
                .map(CloudId::from_name)
                .unwrap_or(op.cloud.clone());
            let renderer = gw
                .plugins
                .adapters
                .iter()
                .find(|a| a.cloud() == cloud)
                .and_then(|a| a.lro_renderer());
            match renderer {
                Some(r) => to_response(r.render(&op, &gw.public_base(secure)), "", ""),
                None => json_resp(200, serde_json::to_value(&op).unwrap_or(Value::Null)),
            }
        }
        ("GET", ["lro"]) => {
            let sb = sandbox.unwrap_or_default();
            json_resp(
                200,
                serde_json::to_value(gw.host.lro.list(&sb)).unwrap_or(Value::Null),
            )
        }
        ("POST", ["sandboxes"]) => {
            let ttl = body.get("ttl").and_then(Value::as_u64);
            let id = body
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| gw.host.ids.hex(12));
            let sb = gw.sandboxes.create(id, gw.host.clock.now(), ttl);
            let mut env: serde_json::Map<String, Value> = env(gw, None, secure)
                .into_iter()
                .map(|(k, v)| (k, Value::String(v)))
                .collect();
            env.insert(
                "AWS_ACCESS_KEY_ID".into(),
                Value::String(sb.access_key.clone()),
            );
            env.insert("MCLE_SANDBOX".into(), Value::String(sb.id.0.clone()));
            json_resp(
                201,
                json!({"id": sb.id, "access_key": sb.access_key, "expires": sb.expires.map(|e| e.unix_timestamp()), "env": env}),
            )
        }
        ("GET", ["sandboxes"]) => json_resp(
            200,
            serde_json::to_value(gw.sandboxes.list()).unwrap_or(Value::Null),
        ),
        ("DELETE", ["sandboxes", id]) => match gw.sandboxes.remove(id) {
            Some(sb) => {
                gw.host.state.reset(Some(&sb.id));
                gw.coverage.reset(Some(&sb.id.0));
                gw.requests.reset(Some(&sb.id.0));
                gw.forget_captures(Some(&sb.id));
                json_resp(200, json!({"deleted": sb.id}))
            }
            None => plain(404, "no such sandbox"),
        },
        ("GET", ["faults"]) => json_resp(
            200,
            serde_json::to_value(gw.faults.list()).unwrap_or(Value::Null),
        ),
        ("POST", ["faults"]) | ("PUT", ["faults"]) => {
            let rules: Result<Vec<FaultRule>, _> = match &body {
                Value::Array(_) => serde_json::from_value(body.clone()),
                Value::Object(o) if o.contains_key("faults") => {
                    serde_json::from_value(o["faults"].clone())
                }
                _ => serde_json::from_value(Value::Array(vec![body.clone()])),
            };
            match rules {
                Ok(r) => {
                    let n = r.len();
                    if m == "PUT" {
                        gw.faults.set(r);
                    } else {
                        gw.faults.add(r);
                    }
                    json_resp(200, json!({"rules": n}))
                }
                Err(e) => plain(400, &format!("bad fault rules: {e}")),
            }
        }
        ("DELETE", ["faults"]) => {
            gw.faults.set(vec![]);
            json_resp(200, json!({"rules": 0}))
        }
        ("GET", ["report"]) => {
            let fmt = qv("format").unwrap_or("md");
            let strict = qv("strict").and_then(Strict::parse).or(gw.config.strict);
            let entries = gw.coverage.entries(sandbox.as_ref().map(|s| s.0.as_str()));
            let text = render(&entries, fmt, strict);
            let ct = match fmt {
                "json" => "application/json",
                "junit" => "application/xml",
                _ => "text/markdown; charset=utf-8",
            };
            to_response(
                OpOutput {
                    status: 200,
                    headers: vec![],
                    body: Body::Text {
                        content_type: ct.into(),
                        data: text,
                    },
                },
                "",
                "",
            )
        }
        ("GET", ["iam", "explain"]) => match qv("request_id").and_then(|r| gw.iam.explain(r)) {
            Some(e) => json_resp(200, serde_json::to_value(e).unwrap_or(Value::Null)),
            None => plain(404, "no IAM decision recorded for that request id"),
        },
        ("POST", ["iam", "mode"]) => match body
            .get("mode")
            .and_then(Value::as_str)
            .and_then(IamMode::parse)
        {
            Some(mode) => {
                gw.iam.set_mode(mode);
                json_resp(200, json!({"iam": mode}))
            }
            None => plain(400, "expected {\"mode\": \"off|audit|enforce\"}"),
        },
        ("POST", ["clock", "advance"]) => {
            let ms = body.get("ms").and_then(Value::as_i64).unwrap_or(0);
            let by = time::Duration::milliseconds(ms);
            // Only a fixed clock moves by exactly what was asked; 0 just reads the time.
            if ms != 0 && !advanced(gw, by) {
                return plain(
                    409,
                    "the clock did not move: this instance uses the real clock. Start it with \
                     --clock fixed:<RFC 3339 time> (or MCLE_CLOCK) to advance time",
                );
            }
            json_resp(200, json!({"now": gw.host.clock.now().unix_timestamp()}))
        }
        ("GET", ["dlq"]) => json_resp(
            200,
            serde_json::to_value(gw.host.bus.dead_letters()).unwrap_or(Value::Null),
        ),
        _ => plain(404, &format!("unknown internal endpoint {m} {}", head.path)),
    }
}

/// Advances the clock and says whether it moved by exactly `by`. The lock keeps another request
/// from advancing it between the two readings.
fn advanced(gw: &Gateway, by: time::Duration) -> bool {
    static ADVANCING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ADVANCING.lock().unwrap_or_else(|e| e.into_inner());
    let before = gw.host.clock.now();
    gw.host.clock.advance(by);
    gw.host.clock.now() - before == by
}

async fn reset(
    gw: &Gateway,
    sandbox: Option<SandboxId>,
    init: Option<&str>,
) -> Response<Full<Bytes>> {
    let provisioner = match init {
        None | Some("0" | "false") => None,
        Some("" | "1" | "true") => match gw.provisioner.get() {
            Some(p) => Some(p),
            None => return plain(501, "this instance has no init hooks"),
        },
        Some(other) => return plain(400, &format!("bad init value `{other}` (use 1 or 0)")),
    };
    let id = sandbox.as_ref().map(|s| s.0.as_str());
    gw.host.state.reset(sandbox.as_ref());
    gw.coverage.reset(id);
    gw.requests.reset(id);
    gw.forget_captures(sandbox.as_ref());
    let mut out = json!({"reset": id.unwrap_or("all")});
    if let Some(p) = provisioner {
        match p.init(sandbox.as_ref()).await {
            Ok(skipped) => out["init"] = json!({"skipped": skipped}),
            Err(e) => return plain(500, &format!("reset done, but init failed: {e}")),
        }
    }
    json_resp(200, out)
}

fn requests(gw: &Gateway, sandbox: SandboxId, q: &[(String, String)]) -> Response<Full<Bytes>> {
    let mut limit = 100;
    let mut filters = Vec::new();
    for (k, v) in q {
        match k.as_str() {
            "sandbox" => {}
            "limit" => match v.parse::<usize>() {
                Ok(n) => limit = n,
                Err(_) => return plain(400, &format!("bad limit `{v}`")),
            },
            "cloud" | "service" | "op" | "level" | "status" | "outcome" | "principal"
            | "request_id" => filters.push((k.as_str(), v.as_str())),
            _ => return plain(400, &format!("unknown filter `{k}`")),
        }
    }
    let records = gw.requests.recent(&sandbox.0, limit, |r| {
        filters.iter().all(|&(k, v)| match k {
            "cloud" => r.cloud == v,
            "service" => r.service == v,
            "op" => r.op == v,
            "level" => r.level.to_string().eq_ignore_ascii_case(v),
            "status" => r.status.to_string() == v,
            "outcome" => r.outcome == v,
            "principal" => r.principal == v,
            _ => r.request_id == v,
        })
    });
    json_resp(200, serde_json::to_value(records).unwrap_or(Value::Null))
}
