//! API Gateway WebSocket APIs: `$connect` on the upgrade, route selection for each message and
//! `$disconnect` when the connection ends.

use crate::invoke_function;
use mcle_cloud_aws::apigw::{self, Matched};
use mcle_cloud_aws::authz::evaluate_documents;
use mcle_cloud_aws::http_event::{body_field, joined, proxy_response};
use mcle_cloud_aws::websocket::{self as ws, Command, Connection};
use mcle_cloud_aws::{egress, outbound};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    Body, CallTarget, CloudError, Decision, Duplex, Host, InternalCall, Message, OpInput, OpOutput,
    RequestContext, ResourceId, Scope, Upgrade,
};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use time::OffsetDateTime;

/// Close codes this side sends.
const NORMAL: u16 = 1000;
const GOING_AWAY: u16 = 1001;
/// What `$disconnect` is told when the close code is not known.
const NO_STATUS: u16 = 1005;

/// What every event of one connection shares.
struct Client {
    host: Host,
    ctx: RequestContext,
    account: String,
    region: String,
    api_id: String,
    stage: String,
    domain: String,
    connection_id: String,
    connected_at: i64,
    source_ip: String,
    user_agent: String,
    /// The handshake's headers and query string.
    headers: Vec<(String, String)>,
    query: Vec<(String, String)>,
    /// `requestContext.authorizer`, or null.
    authorizer: Value,
}

#[derive(Clone, Copy, PartialEq)]
enum Event<'a> {
    Connect,
    /// The body, and whether it is base64.
    Message(&'a str, bool),
    /// The close code.
    Disconnect(u16),
}

fn forbidden() -> CloudError {
    CloudError::access_denied("Forbidden").with_code("ForbiddenException")
}

fn unauthorized() -> CloudError {
    CloudError::new(ErrorKind::Unauthenticated, "Unauthorized").with_code("UnauthorizedException")
}

fn bad_gateway() -> CloudError {
    CloudError::internal("Internal Server Error").with_status(502)
}

fn multi(pairs: &[(String, String)]) -> Value {
    let mut out = Map::new();
    for (k, v) in pairs {
        if let Some(a) = out
            .entry(k.clone())
            .or_insert_with(|| json!([]))
            .as_array_mut()
        {
            a.push(json!(v));
        }
    }
    Value::Object(out)
}

fn single(pairs: &[(String, String)]) -> Value {
    Value::Object(
        pairs
            .iter()
            .map(|(k, v)| (k.clone(), json!(v)))
            .collect::<Map<_, _>>(),
    )
}

const EVENT_TIME: &[time::format_description::FormatItem<'static>] = time::macros::format_description!(
    "[day]/[month repr:short]/[year]:[hour]:[minute]:[second] +0000"
);

impl Client {
    fn now(&self) -> OffsetDateTime {
        self.host.clock.now()
    }

    fn request_context(&self, m: &Matched, event: Event<'_>, request_id: &str) -> Value {
        let now = self.now();
        let kind = match event {
            Event::Connect => "CONNECT",
            Event::Message(..) => "MESSAGE",
            Event::Disconnect(_) => "DISCONNECT",
        };
        let mut c = json!({
            "routeKey": m.route_key,
            "eventType": kind,
            "messageDirection": "IN",
            "connectionId": self.connection_id,
            "connectedAt": self.connected_at,
            "apiId": self.api_id,
            "stage": self.stage,
            "domainName": self.domain,
            "requestId": request_id,
            "extendedRequestId": request_id,
            "requestTime": now.format(EVENT_TIME).unwrap_or_default(),
            "requestTimeEpoch": now.unix_timestamp_nanos() / 1_000_000,
            "identity": { "sourceIp": self.source_ip, "userAgent": self.user_agent },
        });
        match event {
            Event::Message(..) => c["messageId"] = json!(self.host.ids.alnum(16)),
            Event::Disconnect(code) => {
                c["disconnectStatusCode"] = json!(code);
                c["disconnectReason"] = json!("");
            }
            Event::Connect => {}
        }
        if !self.authorizer.is_null() {
            c["authorizer"] = self.authorizer.clone();
        }
        c
    }

    fn event(&self, m: &Matched, event: Event<'_>, request_id: &str) -> Value {
        let mut e = json!({
            "requestContext": self.request_context(m, event, request_id),
            "isBase64Encoded": false,
        });
        match event {
            Event::Message(body, base64) => {
                e["body"] = json!(body);
                e["isBase64Encoded"] = json!(base64);
            }
            Event::Connect | Event::Disconnect(_) => {
                e["headers"] = single(&self.headers);
                e["multiValueHeaders"] = multi(&self.headers);
            }
        }
        if event == Event::Connect && !self.query.is_empty() {
            e["queryStringParameters"] = single(&self.query);
            e["multiValueQueryStringParameters"] = multi(&self.query);
        }
        if m.stage_variables().is_object() {
            e["stageVariables"] = m.stage_variables().clone();
        }
        e
    }

    async fn call(&self, arn: &str, event: &Value) -> Option<mcle_runtime::Outcome> {
        let ctx = RequestContext {
            request_id: self.host.ids.uuid().to_string(),
            ..self.ctx.clone()
        };
        invoke_function(
            &self.host,
            &ctx,
            &self.account,
            &self.region,
            self.now(),
            arn,
            event,
        )
        .await
    }

    /// Whether API Gateway may invoke the function of this route. The question is an internal
    /// call, so that IAM judges and records it like the request of an HTTP API.
    async fn permitted(&self, m: &Matched) -> bool {
        if m.integration["integrationType"] != "AWS_PROXY" {
            return true;
        }
        let Ok(invoker) = self.host.invoker() else {
            return true;
        };
        let call = InternalCall {
            cloud: self.ctx.cloud.clone(),
            target: CallTarget::Op {
                service: "executeapi".into(),
                op: "ExecPostPath".into(),
                path_params: vec![
                    ("apihost".into(), self.domain.clone()),
                    ("path".into(), format!("{}/{}", self.stage, m.route_key)),
                ],
            },
            sandbox: self.ctx.sandbox.clone(),
            principal: self.ctx.principal.clone(),
            scope: Scope::Aws {
                account: self.account.clone(),
                region: self.region.clone(),
            },
            query: Vec::new(),
            headers: Vec::new(),
            body: Value::Null,
            raw: Default::default(),
            origin: ResourceId::Arn {
                partition: "aws".into(),
                service: "execute-api".into(),
                region: self.region.clone(),
                account: self.account.clone(),
                resource: format!("{}/{}/{}", self.api_id, self.stage, m.route_key),
            },
            depth: 1,
        };
        !matches!(invoker.call(call).await, Err(e) if e.details.get("iamDenied").is_some())
    }

    /// Runs the integration of a matched route. `Ok(None)` when there is none to run.
    async fn integrate(
        &self,
        m: &Matched,
        event: Event<'_>,
        request_id: &str,
    ) -> Result<Option<OpOutput>, ()> {
        let i = &m.integration;
        // `$connect` was judged with the upgrade.
        if event != Event::Connect && !self.permitted(m).await {
            return Err(());
        }
        let timeout = Duration::from_millis(i["timeoutInMillis"].as_u64().unwrap_or(29_000));
        match i["integrationType"].as_str() {
            None => Ok(None),
            Some("MOCK") => Ok(Some(OpOutput::empty(mock_status(i)))),
            Some("AWS_PROXY") => {
                let arn = m.lambda(&i["integrationUri"]).ok_or(())?;
                let event = self.event(m, event, request_id);
                match tokio::time::timeout(timeout, self.call(&arn, &event)).await {
                    Ok(Some(o)) if o.error.is_none() => {
                        proxy_response(&o.payload, false).map(Some).ok_or(())
                    }
                    _ => Err(()),
                }
            }
            Some("HTTP_PROXY") => {
                let url = apigw::substitute(
                    i["integrationUri"].as_str().unwrap_or_default(),
                    m.stage_variables(),
                );
                let target = egress::target(&url, &self.ctx.public_base_url).map_err(|_| ())?;
                let body = match event {
                    Event::Message(body, _) => body.to_string(),
                    _ => String::new(),
                };
                let method = match i["integrationMethod"].as_str() {
                    Some("ANY") | None => "POST",
                    Some(m) => m,
                };
                let r = outbound::send(&target, method, &[], body.into(), timeout)
                    .await
                    .map_err(|_| ())?;
                let mut out = OpOutput::empty(r.status);
                if !r.body.is_empty() {
                    out.body = Body::Bytes {
                        content_type: "application/octet-stream".into(),
                        data: r.body,
                    };
                }
                Ok(Some(out))
            }
            Some(_) => Err(()),
        }
    }
}

/// A MOCK integration answers what its template names, else 200.
fn mock_status(integration: &Value) -> u16 {
    integration["requestTemplates"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, t)| serde_json::from_str::<Value>(t.as_str()?).ok())
        .find_map(|t| t["statusCode"].as_u64())
        .and_then(|s| u16::try_from(s).ok())
        .filter(|s| (100..600).contains(s))
        .unwrap_or(200)
}

/// The value an identity source selects, when present and not empty.
fn identity(source: &str, client: &Client, m: &Matched) -> Option<String> {
    let v = if let Some(n) = source.strip_prefix("route.request.header.") {
        client
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(n))
            .map(|(_, v)| v.clone())
    } else if let Some(n) = source.strip_prefix("route.request.querystring.") {
        client
            .query
            .iter()
            .find(|(k, _)| k == n)
            .map(|(_, v)| v.clone())
    } else if let Some(n) = source.strip_prefix("stageVariables.") {
        m.stage_variables()[n].as_str().map(str::to_string)
    } else {
        match source.strip_prefix("context.") {
            Some("connectionId") => Some(client.connection_id.clone()),
            Some("routeKey") => Some(m.route_key.clone()),
            Some("stage") => Some(m.stage_name.clone()),
            Some("apiId") => Some(m.api_id.clone()),
            Some("accountId") => Some(m.account.clone()),
            _ => None,
        }
    };
    v.filter(|v| !v.is_empty())
}

/// Runs the Lambda `REQUEST` authorizer of `$connect` and answers its context.
async fn authorize(client: &Client, m: &Matched, authorizer: &Value) -> Result<Value, CloudError> {
    let sources = authorizer["identitySource"].as_array();
    for s in sources.into_iter().flatten().filter_map(Value::as_str) {
        identity(s, client, m).ok_or_else(unauthorized)?;
    }
    let arn = m.route_arn();
    let mut event = client.event(m, Event::Connect, &client.ctx.request_id);
    event["type"] = json!("REQUEST");
    event["methodArn"] = json!(arn);
    if let Some(o) = event.as_object_mut() {
        o.remove("isBase64Encoded");
    }
    let function = m
        .lambda(&authorizer["authorizerUri"])
        .ok_or_else(bad_gateway)?;
    let outcome = client
        .call(&function, &event)
        .await
        .ok_or_else(bad_gateway)?;
    let result: Value = serde_json::from_slice(&outcome.payload).unwrap_or(Value::Null);
    if outcome.error.is_some() {
        return Err(if result["errorMessage"] == "Unauthorized" {
            unauthorized()
        } else {
            bad_gateway()
        });
    }
    let (Some(principal), Some(policy)) =
        (result["principalId"].as_str(), result.get("policyDocument"))
    else {
        return Err(bad_gateway());
    };
    let decision = evaluate_documents(
        &[("authorizer".into(), policy.clone())],
        "execute-api:Invoke",
        Some(&arn),
        &BTreeMap::new(),
    );
    if !matches!(decision, Decision::Allow { .. }) {
        return Err(forbidden());
    }
    let mut context: Map<String, Value> = result["context"]
        .as_object()
        .map(|o| {
            o.iter()
                .map(|(k, v)| {
                    let s = v.as_str().map_or_else(|| v.to_string(), str::to_string);
                    (k.clone(), json!(s))
                })
                .collect()
        })
        .unwrap_or_default();
    context.insert("principalId".into(), json!(principal));
    Ok(Value::Object(context))
}

/// A route of the stage as it is deployed now, or `None` when the API or stage is gone.
fn route_of(client: &Client, route_key: &str) -> Option<Matched> {
    let (account, region, doc) =
        apigw::find_api(&client.host, &client.ctx.sandbox, &client.api_id)?;
    apigw::websocket_match(
        &account,
        &region,
        &client.api_id,
        &doc,
        &client.stage,
        route_key,
    )
}

/// The message API Gateway sends when it cannot serve one.
fn error_message(client: &Client, text: &str, request_id: &str) -> Message {
    Message::Text(
        json!({
            "message": text,
            "connectionId": client.connection_id,
            "requestId": request_id,
        })
        .to_string(),
    )
}

fn message_of(body: Body) -> Option<Message> {
    match body {
        Body::Empty => None,
        Body::Json(v) => Some(Message::Text(v.to_string())),
        Body::Text { data, .. } => Some(Message::Text(data)),
        Body::Bytes { data, .. } => Some(match std::str::from_utf8(&data) {
            Ok(s) => Message::Text(s.to_string()),
            Err(_) => Message::Binary(data),
        }),
    }
}

/// Selects the route of a message, runs it and answers what goes back to the client.
async fn serve_message(client: Arc<Client>, message: Message) -> Option<Message> {
    let request_id = client.host.ids.uuid().to_string();
    let (text, base64) = match &message {
        Message::Text(t) => (t.clone(), false),
        Message::Binary(b) => {
            let headers = Map::from_iter([("content-type".to_string(), json!("image/*"))]);
            body_field(b, &headers)
        }
    };
    let (_, _, doc) = apigw::find_api(&client.host, &client.ctx.sandbox, &client.api_id)?;
    let expression = doc["api"]["routeSelectionExpression"].as_str()?;
    // `$connect` and its like are never chosen by a message.
    let selected = ws::select_route(expression, &text).filter(|k| !base64 && !k.starts_with('$'));
    let found = selected
        .and_then(|k| route_of(&client, &k))
        .filter(|m| !m.route.is_null())
        .or_else(|| route_of(&client, "$default").filter(|m| !m.route.is_null()));
    let Some(m) = found else {
        return Some(error_message(&client, "Forbidden", &request_id));
    };
    let answers = m.route["routeResponseSelectionExpression"].is_string()
        && m.route["routeResponses"]
            .as_object()
            .is_some_and(|r| !r.is_empty());
    match client
        .integrate(&m, Event::Message(&text, base64), &request_id)
        .await
    {
        Ok(out) => out.filter(|_| answers).and_then(|o| message_of(o.body)),
        Err(()) => Some(error_message(&client, "Internal server error", &request_id)),
    }
}

type Running = Pin<Box<dyn Future<Output = Option<Message>> + Send>>;

/// Resolves when the integration in flight does, and never when there is none.
async fn finished(running: &mut Option<Running>) -> Option<Message> {
    match running {
        Some(f) => f.await,
        None => std::future::pending().await,
    }
}

async fn session(client: Arc<Client>, mut duplex: Box<dyn Duplex>) {
    let (connection, mut commands) = Connection::new(
        &client.account,
        &client.region,
        &client.api_id,
        &client.stage,
        client.now(),
        &client.source_ip,
        &client.user_agent,
    );
    let registration = ws::register(
        &client.host,
        &client.ctx.sandbox,
        &client.connection_id,
        connection.clone(),
    );
    // One message is handled at a time; what the management API sends goes out meanwhile.
    let mut running: Option<Running> = None;
    let mut status = NO_STATUS;
    loop {
        tokio::select! {
            command = commands.recv() => match command {
                Some(Command::Send(m)) => {
                    connection.touch(client.now());
                    if duplex.send(m).await.is_err() {
                        break;
                    }
                }
                Some(Command::Close) | None => {
                    duplex.close(NORMAL).await;
                    status = NORMAL;
                    break;
                }
            },
            incoming = duplex.recv(), if running.is_none() => {
                let Some(message) = incoming else {
                    status = duplex.close_code().unwrap_or(NO_STATUS);
                    break;
                };
                connection.touch(client.now());
                if route_of(&client, "$default").is_none() {
                    duplex.close(GOING_AWAY).await;
                    status = GOING_AWAY;
                    break;
                }
                running = Some(Box::pin(serve_message(client.clone(), message)));
            }
            reply = finished(&mut running) => {
                running = None;
                if let Some(reply) = reply {
                    if duplex.send(reply).await.is_err() {
                        break;
                    }
                }
            }
        }
    }
    drop(registration);
    // A reset removes the API before its connections close, so nothing runs for them.
    if let Some(m) = route_of(&client, "$disconnect").filter(|m| !m.route.is_null()) {
        let request_id = client.host.ids.uuid().to_string();
        // The client is gone: a failure has nobody to be reported to.
        let _ = client
            .integrate(&m, Event::Disconnect(status), &request_id)
            .await;
    }
}

/// Whether the call names a WebSocket API.
pub fn serves(host: &Host, ctx: &RequestContext, input: &OpInput) -> bool {
    input
        .param("apihost")
        .and_then(|h| h.split('.').next())
        .and_then(|id| apigw::find_api(host, &ctx.sandbox, id))
        .is_some_and(|(_, _, doc)| apigw::is_websocket(&doc["api"]))
}

/// Runs `$connect` for an upgrade to `.../<api host>/<stage>` and, when it succeeds, accepts
/// the connection.
pub async fn upgrade(
    host: &Host,
    ctx: &RequestContext,
    input: OpInput,
) -> Result<Upgrade, CloudError> {
    let rest = input.path.strip_prefix(apigw::PREFIX).unwrap_or_default();
    let (domain, path) = rest.split_once('/').unwrap_or((rest, ""));
    let domain = domain.to_ascii_lowercase();
    let api_id = domain.split('.').next().unwrap_or_default().to_string();
    let Some((account, region, doc)) = apigw::find_api(host, &ctx.sandbox, &api_id) else {
        return Err(forbidden());
    };
    if !apigw::is_websocket(&doc["api"]) {
        return Err(
            CloudError::invalid("this API does not accept WebSocket connections")
                .with_code("BadRequestException"),
        );
    }
    if doc["api"]["disableExecuteApiEndpoint"] == true {
        return Err(forbidden());
    }
    let stage = path.trim_end_matches('/').to_string();
    let Some(m) = apigw::websocket_match(&account, &region, &api_id, &doc, &stage, "$connect")
    else {
        return Err(forbidden());
    };
    let header = |n: &str| input.header(n).unwrap_or_default();
    let now = host.clock.now();
    let source_ip = header("x-forwarded-for")
        .split(',')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("127.0.0.1")
        .to_string();
    let mut client = Client {
        host: host.clone(),
        ctx: ctx.clone(),
        account,
        region,
        api_id,
        stage,
        domain,
        connection_id: format!("{}=", host.ids.alnum(15)),
        connected_at: (now.unix_timestamp_nanos() / 1_000_000) as i64,
        source_ip,
        user_agent: header("user-agent").to_string(),
        headers: input.headers.clone(),
        query: input.query.clone(),
        authorizer: Value::Null,
    };
    if let Some(a) = &m.authorizer {
        client.authorizer = authorize(&client, &m, a).await?;
    }
    let mut protocol = None;
    if !m.route.is_null() {
        let out = client
            .integrate(&m, Event::Connect, &ctx.request_id)
            .await
            .map_err(|()| bad_gateway())?;
        if let Some(out) = out {
            if !(200..300).contains(&out.status) {
                let kind = if out.status == 401 {
                    ErrorKind::Unauthenticated
                } else {
                    ErrorKind::AccessDenied
                };
                return Err(CloudError::new(kind, "the $connect integration refused")
                    .with_status(out.status));
            }
            let requested = joined(&input.headers, true);
            let offered: Vec<&str> = requested
                .get("sec-websocket-protocol")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .collect();
            protocol = out
                .headers
                .into_iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("sec-websocket-protocol"))
                .map(|(_, v)| v)
                .filter(|v| offered.contains(&v.as_str()));
        }
    }
    let client = Arc::new(client);
    let mut upgrade = Upgrade::new(move |duplex| session(client, duplex));
    upgrade.protocol = protocol;
    upgrade.limits = ws::LIMITS;
    Ok(upgrade)
}
