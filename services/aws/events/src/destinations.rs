//! Connections and API destinations. Requests go only where `mcle_cloud_aws::egress` allows,
//! and a connection's secrets are never returned or logged.

use base64::Engine as _;
use bytes::Bytes;
use mcle_cloud_aws::{egress, outbound};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, Host, OpInput, RequestContext, Scope, Store, DEPTH_HEADER};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
const TIMEOUT: Duration = Duration::from_secs(5);
/// The most of an answer handed back to the caller.
const MAX_ANSWER: usize = 256 * 1024;
const MAX_PARAMETERS: usize = 100;

pub(crate) fn handles(op: &str) -> bool {
    op.ends_with("Connection")
        || op.ends_with("Connections")
        || op.ends_with("ApiDestination")
        || op.ends_with("ApiDestinations")
}

pub(crate) struct Destinations {
    host: Host,
    connections: Store<Value>,
    destinations: Store<Value>,
    /// Requests each destination has had in the current second.
    rates: Mutex<HashMap<String, (Instant, u64)>>,
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ValidationException")
}

fn missing(what: &str, name: &str) -> CloudError {
    CloudError::not_found(format!(
        "Failed to describe the {what}(s). {what} {name} does not exist."
    ))
    .with_code("ResourceNotFoundException")
}

fn location(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn key(ctx: &RequestContext, name: &str) -> String {
    let (account, region) = location(ctx);
    format!("{account}/{region}/{name}")
}

fn name_of(b: &Value) -> Result<&str, CloudError> {
    b["Name"]
        .as_str()
        .filter(|n| {
            (1..=64).contains(&n.len())
                && n.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        })
        .ok_or_else(|| invalid("Name must be 1 to 64 letters, digits, '-', '_' or '.'"))
}

fn text<'a>(v: &'a Value, what: &str) -> Result<&'a str, CloudError> {
    v.as_str()
        .filter(|s| !s.is_empty() && s.len() <= 8192)
        .ok_or_else(|| invalid(format!("{what} is required")))
}

/// A URL MCLE may send to. `*` path segments are filled in per request.
fn allowed(url: &str, public_base: &str) -> Result<(), CloudError> {
    egress::target(url, public_base)
        .map(|_| ())
        .map_err(invalid)
}

const FORBIDDEN_HEADERS: [&str; 4] = ["host", "content-length", "connection", "transfer-encoding"];

fn check_parameters(p: &Value, what: &str) -> Result<(), CloudError> {
    let Some(o) = p.as_object() else {
        return match p.is_null() {
            true => Ok(()),
            false => Err(invalid(format!("{what} must be an object"))),
        };
    };
    for (member, list) in o {
        if ![
            "HeaderParameters",
            "QueryStringParameters",
            "BodyParameters",
        ]
        .contains(&member.as_str())
        {
            return Err(invalid(format!("Unknown member {what}.{member}")));
        }
        let list = list.as_array().map(Vec::as_slice).unwrap_or_default();
        if list.len() > MAX_PARAMETERS {
            return Err(invalid(format!("{what}.{member} has too many entries")));
        }
        for e in list {
            let name = text(&e["Key"], "Key")?;
            if member == "HeaderParameters"
                && FORBIDDEN_HEADERS.contains(&name.to_ascii_lowercase().as_str())
            {
                return Err(invalid(format!("the {name} header cannot be set")));
            }
        }
    }
    Ok(())
}

fn check_auth(kind: &str, auth: &Value, public_base: &str) -> Result<(), CloudError> {
    let member = match kind {
        "BASIC" => "BasicAuthParameters",
        "API_KEY" => "ApiKeyAuthParameters",
        "OAUTH_CLIENT_CREDENTIALS" => "OAuthParameters",
        _ => {
            return Err(invalid(
                "AuthorizationType must be BASIC, API_KEY or OAUTH_CLIENT_CREDENTIALS",
            ))
        }
    };
    for (k, v) in auth.as_object().into_iter().flatten() {
        if !v.is_null() && k != member && k != "InvocationHttpParameters" {
            return Err(invalid(format!(
                "MCLE does not accept AuthParameters.{k} here"
            )));
        }
    }
    check_parameters(
        &auth["InvocationHttpParameters"],
        "InvocationHttpParameters",
    )?;
    let p = &auth[member];
    match kind {
        "BASIC" => {
            text(&p["Username"], "Username")?;
            text(&p["Password"], "Password")?;
        }
        "API_KEY" => {
            let name = text(&p["ApiKeyName"], "ApiKeyName")?;
            if FORBIDDEN_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
                return Err(invalid(format!("the {name} header cannot be set")));
            }
            text(&p["ApiKeyValue"], "ApiKeyValue")?;
        }
        _ => {
            text(&p["ClientParameters"]["ClientID"], "ClientID")?;
            text(&p["ClientParameters"]["ClientSecret"], "ClientSecret")?;
            allowed(
                text(&p["AuthorizationEndpoint"], "AuthorizationEndpoint")?,
                public_base,
            )?;
            text(&p["HttpMethod"], "HttpMethod")?;
            check_parameters(&p["OAuthHttpParameters"], "OAuthHttpParameters")?;
        }
    }
    Ok(())
}

/// Parameters without the values marked secret.
fn public_parameters(p: &Value) -> Value {
    let mut out = p.clone();
    for list in out.as_object_mut().into_iter().flatten().map(|(_, v)| v) {
        for e in list.as_array_mut().into_iter().flatten() {
            if e["IsValueSecret"] == true {
                if let Some(o) = e.as_object_mut() {
                    o.remove("Value");
                }
            }
        }
    }
    out
}

/// The authorization parameters a client may see again.
fn public_auth(auth: &Value) -> Value {
    let mut out = Map::new();
    if let Some(p) = auth.get("BasicAuthParameters").filter(|v| !v.is_null()) {
        out.insert(
            "BasicAuthParameters".into(),
            json!({"Username": p["Username"]}),
        );
    }
    if let Some(p) = auth.get("ApiKeyAuthParameters").filter(|v| !v.is_null()) {
        out.insert(
            "ApiKeyAuthParameters".into(),
            json!({"ApiKeyName": p["ApiKeyName"]}),
        );
    }
    if let Some(p) = auth.get("OAuthParameters").filter(|v| !v.is_null()) {
        let mut o = json!({
            "ClientParameters": {"ClientID": p["ClientParameters"]["ClientID"]},
            "AuthorizationEndpoint": p["AuthorizationEndpoint"],
            "HttpMethod": p["HttpMethod"],
        });
        if !p["OAuthHttpParameters"].is_null() {
            o["OAuthHttpParameters"] = public_parameters(&p["OAuthHttpParameters"]);
        }
        out.insert("OAuthParameters".into(), o);
    }
    if let Some(p) = auth
        .get("InvocationHttpParameters")
        .filter(|v| !v.is_null())
    {
        out.insert("InvocationHttpParameters".into(), public_parameters(p));
    }
    Value::Object(out)
}

/// The stored record without its authorization parameters.
fn summary(record: &Value) -> Value {
    let mut out = record.clone();
    if let Some(o) = out.as_object_mut() {
        o.remove("AuthParameters");
    }
    out
}

fn pairs(p: &Value, member: &str) -> Vec<(String, String)> {
    p[member]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| Some((e["Key"].as_str()?.into(), e["Value"].as_str()?.into())))
        .collect()
}

fn form(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| {
            format!(
                "{}={}",
                mcle_sdk::util::percent_encode(k),
                mcle_sdk::util::percent_encode(v)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn failed(status: u16, message: String) -> CloudError {
    let kind = match status {
        429 => ErrorKind::Throttled,
        500..=599 => ErrorKind::Internal,
        _ => ErrorKind::InvalidArgument,
    };
    CloudError::new(kind, message).with_code("ApiDestinationInvocationError")
}

impl Destinations {
    pub(crate) fn new(host: &Host) -> Self {
        Destinations {
            host: host.clone(),
            connections: Store::new(host.state.clone(), "events-connections"),
            destinations: Store::new(host.state.clone(), "events-api-destinations"),
            rates: Mutex::new(HashMap::new()),
        }
    }

    fn now(&self) -> f64 {
        self.host.clock.now().unix_timestamp() as f64
    }

    pub(crate) async fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let b = &input.body;
        match op {
            "CreateConnection" => self.put_connection(ctx, b, true),
            "UpdateConnection" => self.put_connection(ctx, b, false),
            "DescribeConnection" => {
                let c = self.connection(ctx, name_of(b)?)?;
                let mut out = summary(&c);
                out["AuthParameters"] = public_auth(&c["AuthParameters"]);
                Ok(out)
            }
            "DeauthorizeConnection" => {
                let name = name_of(b)?;
                let mut c = self.connection(ctx, name)?;
                c["ConnectionState"] = json!("DEAUTHORIZED");
                c["LastModifiedTime"] = json!(self.now());
                self.connections.put(&ctx.sandbox, &key(ctx, name), &c)?;
                Ok(state_of(&c, "Connection"))
            }
            "DeleteConnection" => {
                let name = name_of(b)?;
                let mut c = self
                    .connections
                    .delete(&ctx.sandbox, &key(ctx, name))
                    .ok_or_else(|| missing("connection", name))?;
                c["ConnectionState"] = json!("DELETING");
                Ok(state_of(&c, "Connection"))
            }
            "ListConnections" => list(&self.connections, ctx, b, "Connections", summary),
            "CreateApiDestination" => self.put_destination(ctx, b, true),
            "UpdateApiDestination" => self.put_destination(ctx, b, false),
            "DescribeApiDestination" => self.destination(ctx, name_of(b)?),
            "DeleteApiDestination" => {
                let name = name_of(b)?;
                self.destinations
                    .delete(&ctx.sandbox, &key(ctx, name))
                    .ok_or_else(|| missing("api-destination", name))?;
                Ok(json!({}))
            }
            "ListApiDestinations" => {
                list(&self.destinations, ctx, b, "ApiDestinations", Value::clone)
            }
            "InvokeApiDestination" => self.invoke(ctx, input).await,
            _ => Err(CloudError::not_implemented("events", op)),
        }
    }

    fn connection(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        self.connections
            .get(&ctx.sandbox, &key(ctx, name))
            .ok_or_else(|| missing("connection", name))
    }

    fn destination(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        let mut d = self
            .destinations
            .get(&ctx.sandbox, &key(ctx, name))
            .ok_or_else(|| missing("api-destination", name))?;
        d["ApiDestinationState"] = json!(self.destination_state(ctx, &d));
        Ok(d)
    }

    /// A destination is active while its connection is authorized.
    fn destination_state(&self, ctx: &RequestContext, d: &Value) -> &'static str {
        let arn = d["ConnectionArn"].as_str().unwrap_or_default();
        match self.connection_by_arn(ctx, arn) {
            Ok(c) if c["ConnectionState"] == "AUTHORIZED" => "ACTIVE",
            _ => "INACTIVE",
        }
    }

    fn connection_by_arn(&self, ctx: &RequestContext, arn: &str) -> Result<Value, CloudError> {
        let name = arn.split('/').nth(1).unwrap_or_default();
        self.connection(ctx, name)
            .ok()
            .filter(|c| c["ConnectionArn"] == arn)
            .ok_or_else(|| missing("connection", arn))
    }

    fn put_connection(
        &self,
        ctx: &RequestContext,
        b: &Value,
        create: bool,
    ) -> Result<Value, CloudError> {
        let name = name_of(b)?;
        for member in ["InvocationConnectivityParameters", "KmsKeyIdentifier"] {
            if !b[member].is_null() {
                return Err(invalid(format!("MCLE does not support {member}")));
            }
        }
        let k = key(ctx, name);
        let existing = self.connections.get(&ctx.sandbox, &k);
        let mut c = match (existing, create) {
            (Some(_), true) => {
                return Err(
                    CloudError::conflict(format!("Connection {name} already exists."))
                        .with_code("ResourceAlreadyExistsException"),
                )
            }
            (None, false) => return Err(missing("connection", name)),
            (Some(c), false) => c,
            (None, true) => {
                let (account, region) = location(ctx);
                let id = self.host.ids.uuid();
                json!({
                    "Name": name,
                    "ConnectionArn": format!("arn:aws:events:{region}:{account}:connection/{name}/{id}"),
                    "CreationTime": self.now(),
                    "AuthParameters": {},
                })
            }
        };
        if let Some(kind) = b["AuthorizationType"].as_str() {
            if c["AuthorizationType"] != kind {
                c["AuthParameters"] = json!({});
            }
            c["AuthorizationType"] = json!(kind);
        }
        if let Some(auth) = b["AuthParameters"].as_object() {
            if auth
                .get("ConnectivityParameters")
                .is_some_and(|v| !v.is_null())
            {
                return Err(invalid("MCLE does not support ConnectivityParameters"));
            }
            for (k, v) in auth {
                if !v.is_null() {
                    c["AuthParameters"][k] = v.clone();
                }
            }
        }
        if let Some(d) = b["Description"].as_str() {
            c["Description"] = json!(d);
        }
        check_auth(
            c["AuthorizationType"].as_str().unwrap_or_default(),
            &c["AuthParameters"],
            &self.host.config().public_base_url,
        )?;
        c["ConnectionState"] = json!("AUTHORIZED");
        c["LastModifiedTime"] = json!(self.now());
        c["LastAuthorizedTime"] = json!(self.now());
        self.connections.put(&ctx.sandbox, &k, &c)?;
        Ok(state_of(&c, "Connection"))
    }

    fn put_destination(
        &self,
        ctx: &RequestContext,
        b: &Value,
        create: bool,
    ) -> Result<Value, CloudError> {
        let name = name_of(b)?;
        let k = key(ctx, name);
        let existing = self.destinations.get(&ctx.sandbox, &k);
        let mut d = match (existing, create) {
            (Some(_), true) => {
                return Err(
                    CloudError::conflict(format!("Api-destination {name} already exists."))
                        .with_code("ResourceAlreadyExistsException"),
                )
            }
            (None, false) => return Err(missing("api-destination", name)),
            (Some(d), false) => d,
            (None, true) => {
                let (account, region) = location(ctx);
                let id = self.host.ids.uuid();
                json!({
                    "Name": name,
                    "ApiDestinationArn": format!("arn:aws:events:{region}:{account}:api-destination/{name}/{id}"),
                    "CreationTime": self.now(),
                    "InvocationRateLimitPerSecond": 300,
                })
            }
        };
        for member in [
            "Description",
            "ConnectionArn",
            "InvocationEndpoint",
            "HttpMethod",
            "InvocationRateLimitPerSecond",
        ] {
            if !b[member].is_null() {
                d[member] = b[member].clone();
            }
        }
        allowed(
            text(&d["InvocationEndpoint"], "InvocationEndpoint")?,
            &self.host.config().public_base_url,
        )?;
        let method = text(&d["HttpMethod"], "HttpMethod")?;
        if !["POST", "GET", "HEAD", "OPTIONS", "PUT", "PATCH", "DELETE"].contains(&method) {
            return Err(invalid("HttpMethod is not an HTTP method"));
        }
        if d["InvocationRateLimitPerSecond"]
            .as_u64()
            .is_none_or(|n| n == 0)
        {
            return Err(invalid(
                "InvocationRateLimitPerSecond must be a positive integer",
            ));
        }
        self.connection_by_arn(ctx, text(&d["ConnectionArn"], "ConnectionArn")?)?;
        d["LastModifiedTime"] = json!(self.now());
        self.destinations.put(&ctx.sandbox, &k, &d)?;
        d["ApiDestinationState"] = json!(self.destination_state(ctx, &d));
        Ok(state_of(&d, "ApiDestination"))
    }

    fn within_rate(&self, arn: &str, limit: u64) -> bool {
        let mut rates = self.rates.lock().unwrap_or_else(|p| p.into_inner());
        let entry = rates.entry(arn.to_string()).or_insert((Instant::now(), 0));
        if entry.0.elapsed() >= Duration::from_secs(1) {
            *entry = (Instant::now(), 0);
        }
        entry.1 += 1;
        entry.1 <= limit
    }

    async fn request(
        &self,
        url: &str,
        method: &str,
        headers: &[(String, String)],
        body: Bytes,
    ) -> Result<outbound::Response, String> {
        let public = self.host.config().public_base_url;
        let target = egress::target(url, &public)?;
        outbound::send(&target, method, headers, body, TIMEOUT).await
    }

    /// The `authorization` header of a connection.
    async fn authorization(&self, c: &Value) -> Result<Option<(String, String)>, CloudError> {
        let auth = &c["AuthParameters"];
        let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
        match c["AuthorizationType"].as_str().unwrap_or_default() {
            "BASIC" => {
                let p = &auth["BasicAuthParameters"];
                let token = B64.encode(format!("{}:{}", s(&p["Username"]), s(&p["Password"])));
                Ok(Some(("authorization".into(), format!("Basic {token}"))))
            }
            "API_KEY" => {
                let p = &auth["ApiKeyAuthParameters"];
                Ok(Some((s(&p["ApiKeyName"]), s(&p["ApiKeyValue"]))))
            }
            _ => {
                let p = &auth["OAuthParameters"];
                let extra = &p["OAuthHttpParameters"];
                let mut body = vec![("grant_type".to_string(), "client_credentials".to_string())];
                body.push(("client_id".into(), s(&p["ClientParameters"]["ClientID"])));
                body.push((
                    "client_secret".into(),
                    s(&p["ClientParameters"]["ClientSecret"]),
                ));
                body.extend(pairs(extra, "BodyParameters"));
                let mut url = s(&p["AuthorizationEndpoint"]);
                let query = pairs(extra, "QueryStringParameters");
                if !query.is_empty() {
                    url.push(if url.contains('?') { '&' } else { '?' });
                    url.push_str(&form(&query));
                }
                let mut headers = pairs(extra, "HeaderParameters");
                headers.push((
                    "content-type".into(),
                    "application/x-www-form-urlencoded".into(),
                ));
                let out = self
                    .request(
                        &url,
                        &s(&p["HttpMethod"]),
                        &headers,
                        Bytes::from(form(&body)),
                    )
                    .await
                    .map_err(|e| failed(503, format!("the token request failed: {e}")))?;
                let token = serde_json::from_slice::<Value>(&out.body)
                    .ok()
                    .and_then(|v| v["access_token"].as_str().map(str::to_string))
                    .filter(|_| (200..300).contains(&out.status))
                    .ok_or_else(|| {
                        failed(
                            out.status,
                            format!("the token endpoint answered {} with no token", out.status),
                        )
                    })?;
                Ok(Some(("authorization".into(), format!("Bearer {token}"))))
            }
        }
    }

    /// The call a rule or pipe makes to a destination, made as its role.
    async fn invoke(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        if input.header(DEPTH_HEADER).is_none() {
            return Err(invalid("Could not find operation InvokeApiDestination"));
        }
        let b = &input.body;
        let arn = text(&b["ApiDestinationArn"], "ApiDestinationArn")?;
        let name = arn.split('/').nth(1).unwrap_or_default();
        let d = self.destination(ctx, name)?;
        if d["ApiDestinationArn"] != arn {
            return Err(missing("api-destination", arn));
        }
        let c = self.connection_by_arn(ctx, d["ConnectionArn"].as_str().unwrap_or_default())?;
        if c["ConnectionState"] != "AUTHORIZED" {
            return Err(failed(
                400,
                format!("the connection of {name} is not authorized"),
            ));
        }
        let limit = d["InvocationRateLimitPerSecond"].as_u64().unwrap_or(300);
        if !self.within_rate(arn, limit) {
            return Err(failed(
                429,
                format!("{name} is over its invocation rate limit"),
            ));
        }

        let common = &c["AuthParameters"]["InvocationHttpParameters"];
        let own = &b["HttpParameters"];
        let string_map = |v: &Value| -> Vec<(String, String)> {
            v.as_object()
                .into_iter()
                .flatten()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect()
        };
        let mut url = d["InvocationEndpoint"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let values = own["PathParameterValues"].as_array();
        for value in values.into_iter().flatten().take(MAX_PARAMETERS) {
            let value = mcle_sdk::util::percent_encode(value.as_str().unwrap_or_default());
            url = url.replacen('*', &value, 1);
        }
        let mut query = string_map(&own["QueryStringParameters"]);
        query.extend(pairs(common, "QueryStringParameters"));
        if !query.is_empty() {
            url.push(if url.contains('?') { '&' } else { '?' });
            url.push_str(&form(&query));
        }
        let mut headers = vec![
            (
                "content-type".to_string(),
                "application/json; charset=utf-8".to_string(),
            ),
            (
                "user-agent".into(),
                "Amazon/EventBridge/ApiDestinations".into(),
            ),
        ];
        for (k, v) in string_map(&own["HeaderParameters"])
            .into_iter()
            .chain(pairs(common, "HeaderParameters"))
        {
            if !FORBIDDEN_HEADERS.contains(&k.to_ascii_lowercase().as_str()) {
                headers.retain(|(name, _)| !name.eq_ignore_ascii_case(&k));
                headers.push((k, v));
            }
        }
        if let Some((k, v)) = self.authorization(&c).await? {
            headers.retain(|(name, _)| !name.eq_ignore_ascii_case(&k));
            headers.push((k, v));
        }
        let mut payload = b["Payload"].as_str().unwrap_or_default().to_string();
        let extra = pairs(common, "BodyParameters");
        if !extra.is_empty() {
            if let Ok(Value::Object(mut o)) = serde_json::from_str(&payload) {
                for (k, v) in extra {
                    o.insert(k, Value::String(v));
                }
                payload = Value::Object(o).to_string();
            }
        }
        let method = d["HttpMethod"].as_str().unwrap_or("POST");
        let out = self
            .request(&url, method, &headers, Bytes::from(payload))
            .await
            .map_err(|e| failed(503, format!("the request to {name} failed: {e}")))?;
        if !(200..300).contains(&out.status) {
            return Err(failed(
                out.status,
                format!("{name} answered {}", out.status),
            ));
        }
        let answer = &out.body[..out.body.len().min(MAX_ANSWER)];
        let answer = serde_json::from_slice(answer)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(answer).into_owned()));
        Ok(json!({"StatusCode": out.status, "Body": answer}))
    }
}

/// The answer to a create, update or delete.
fn state_of(record: &Value, kind: &str) -> Value {
    let mut out = Map::new();
    for k in [
        format!("{kind}Arn"),
        format!("{kind}State"),
        "CreationTime".into(),
        "LastModifiedTime".into(),
        "LastAuthorizedTime".into(),
    ] {
        if !record[&k].is_null() {
            out.insert(k.clone(), record[&k].clone());
        }
    }
    Value::Object(out)
}

fn list(
    store: &Store<Value>,
    ctx: &RequestContext,
    b: &Value,
    member: &str,
    view: impl Fn(&Value) -> Value,
) -> Result<Value, CloudError> {
    let limit = match &b["Limit"] {
        Value::Null => 100,
        v => v
            .as_u64()
            .filter(|n| (1..=100).contains(n))
            .ok_or_else(|| invalid("Limit must be between 1 and 100"))? as usize,
    };
    let q = |k: &str| b[k].as_str().unwrap_or_default();
    let after = q("NextToken");
    let mut found = store
        .list(&ctx.sandbox, &key(ctx, ""))
        .into_iter()
        .map(|(_, v)| v)
        .filter(|v| {
            let name = v["Name"].as_str().unwrap_or_default();
            name > after
                && name.starts_with(q("NamePrefix"))
                && b["ConnectionState"]
                    .as_str()
                    .is_none_or(|s| v["ConnectionState"] == s)
                && b["ConnectionArn"]
                    .as_str()
                    .is_none_or(|s| v["ConnectionArn"] == s)
        });
    let page: Vec<Value> = found.by_ref().take(limit).collect();
    let mut out = json!({ member: page.iter().map(view).collect::<Vec<_>>() });
    if found.next().is_some() {
        out["NextToken"] = page.last().map_or(Value::Null, |v| v["Name"].clone());
    }
    Ok(out)
}
