//! Lambda@Edge: the event of each trigger, the call to the function, and what may come back.

use super::config::{list, number, text, truthy};
use super::events::reason;
use super::http::{Failure, Headers, Req, Resp};
use super::Exchange;
use crate::rules;
use base64::Engine as _;
use bytes::Bytes;
use mcle_runtime::Functions;
use serde_json::{json, Map, Value};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
/// Largest request body a function is shown.
const VIEWER_BODY: usize = 40 * 1024;
const ORIGIN_BODY: usize = 1024 * 1024;
/// Largest response a request event may make up.
const VIEWER_RESPONSE: usize = 40 * 1024;
const ORIGIN_RESPONSE: usize = 1024 * 1024;

fn invalid(why: impl std::fmt::Display) -> Failure {
    Failure::edge(
        502,
        format!("The Lambda function result failed validation. {why}"),
    )
}

/// `cloudfront-viewer-country` as the events spell it, `CloudFront-Viewer-Country`.
fn spelled(name: &str) -> String {
    name.split('-')
        .map(|part| match part {
            "cloudfront" => "CloudFront".to_string(),
            p => {
                let mut c = p.chars();
                c.next()
                    .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
                    .unwrap_or_default()
            }
        })
        .collect::<Vec<_>>()
        .join("-")
}

fn headers_object(headers: &Headers) -> Value {
    let mut out = Map::new();
    for (name, value) in &headers.0 {
        let all = out.entry(name.clone()).or_insert_with(|| json!([]));
        if let Some(all) = all.as_array_mut() {
            all.push(json!({ "key": spelled(name), "value": value }));
        }
    }
    Value::Object(out)
}

fn headers_of(v: &Value) -> Result<Headers, Failure> {
    let Some(map) = v.as_object() else {
        return match v {
            Value::Null => Ok(Headers::default()),
            _ => Err(invalid("headers must be an object.")),
        };
    };
    let mut out = Headers::default();
    for (name, values) in map {
        let lower = name.to_ascii_lowercase();
        if *name != lower {
            return Err(invalid(format!(
                "The header name {name} must be lower case."
            )));
        }
        for one in values
            .as_array()
            .ok_or_else(|| invalid(format!("headers.{name} must be an array.")))?
        {
            if one["key"]
                .as_str()
                .is_some_and(|k| !k.eq_ignore_ascii_case(name))
            {
                return Err(invalid(format!(
                    "The key of headers.{name} does not match."
                )));
            }
            let value = one["value"]
                .as_str()
                .filter(|s| !s.contains(['\r', '\n', '\0']))
                .ok_or_else(|| invalid(format!("headers.{name} needs a string value.")))?;
            out.push(&lower, value);
        }
    }
    Ok(out)
}

fn check(event_type: &str, before: &Headers, after: &Headers) -> Result<(), Failure> {
    rules::check_headers(event_type, &before.0, &after.0).map_err(invalid)
}

fn custom_headers(origin: &Value) -> Value {
    let mut out = Headers::default();
    for h in list(origin, "CustomHeaders", "OriginCustomHeader") {
        out.push(text(&h, "HeaderName"), text(&h, "HeaderValue"));
    }
    headers_object(&out)
}

/// The `origin` member of an origin-facing request event.
fn origin_object(origin: &Value) -> Value {
    let domain = text(origin, "DomainName");
    let path = text(origin, "OriginPath");
    if origin["CustomOriginConfig"].is_null() {
        let identity = text(&origin["S3OriginConfig"], "OriginAccessIdentity");
        return json!({ "s3": {
            "authMethod": if identity.is_empty() { "none" } else { "origin-access-identity" },
            "customHeaders": custom_headers(origin),
            "domainName": domain,
            "path": path,
            "region": "",
        }});
    }
    let c = &origin["CustomOriginConfig"];
    let protocol = match text(c, "OriginProtocolPolicy") {
        "https-only" => "https",
        _ => "http",
    };
    let port = &c[if protocol == "https" {
        "HTTPSPort"
    } else {
        "HTTPPort"
    }];
    json!({ "custom": {
        "customHeaders": custom_headers(origin),
        "domainName": domain,
        "keepaliveTimeout": number(&c["OriginKeepaliveTimeout"]).unwrap_or(5),
        "path": path,
        "port": number(port).unwrap_or(if protocol == "https" { 443 } else { 80 }),
        "protocol": protocol,
        "readTimeout": number(&c["OriginReadTimeout"]).unwrap_or(30),
        "sslProtocols": ["TLSv1.2"],
    }})
}

/// Puts an `origin` the function changed back into the origin it will be sent to.
fn apply_origin(origin: &mut Value, changed: &Value) -> Result<(), Failure> {
    let (kind, o) = match (&changed["custom"], &changed["s3"]) {
        (c, Value::Null) if c.is_object() => ("custom", c),
        (Value::Null, s) if s.is_object() => ("s3", s),
        _ => return Err(invalid("origin must have either custom or s3.")),
    };
    let domain = o["domainName"]
        .as_str()
        .filter(|d| !d.is_empty() && !d.contains(['/', ':', ' ']))
        .ok_or_else(|| invalid("origin.domainName is not a domain name."))?;
    let path = o["path"].as_str().unwrap_or_default();
    if !path.is_empty() && (!path.starts_with('/') || path.ends_with('/')) {
        return Err(invalid(
            "origin.path must start with / and not end with one.",
        ));
    }
    origin["DomainName"] = json!(domain);
    origin["OriginPath"] = json!(path);
    let all: Vec<Value> = headers_of(&o["customHeaders"])?
        .0
        .iter()
        .map(|(k, v)| json!({ "HeaderName": k, "HeaderValue": v }))
        .collect();
    origin["CustomHeaders"] = json!({ "Items": { "OriginCustomHeader": all } });
    if kind == "custom" {
        let protocol = o["protocol"]
            .as_str()
            .filter(|p| matches!(*p, "http" | "https"))
            .ok_or_else(|| invalid("origin.custom.protocol must be http or https."))?;
        let port = number(&o["port"])
            .filter(|p| *p == 80 || *p == 443 || (1024..=65535).contains(p))
            .ok_or_else(|| invalid("origin.custom.port must be 80, 443 or 1024 to 65535."))?;
        origin["CustomOriginConfig"] = json!({
            "HTTPPort": port,
            "HTTPSPort": port,
            "OriginProtocolPolicy": format!("{protocol}-only"),
            "OriginReadTimeout": number(&o["readTimeout"]).unwrap_or(30),
        });
        if let Some(map) = origin.as_object_mut() {
            map.remove("S3OriginConfig");
            map.remove("OriginAccessControlId");
        }
    } else if let Some(map) = origin.as_object_mut() {
        map.remove("CustomOriginConfig");
        if o["authMethod"] == "none" {
            map.insert("S3OriginConfig".into(), json!({}));
        }
    }
    Ok(())
}

fn decoded(data: &Value, encoding: &Value) -> Result<Bytes, Failure> {
    let data = data
        .as_str()
        .ok_or_else(|| invalid("body must be a string."))?;
    match encoding.as_str() {
        None | Some("text") => Ok(Bytes::from(data.to_string())),
        Some("base64") => B64
            .decode(data)
            .map(Bytes::from)
            .map_err(|_| invalid("body is not valid base64.")),
        Some(_) => Err(invalid("bodyEncoding must be text or base64.")),
    }
}

/// A response made up by a request function, or an origin or viewer response it changed.
fn response_of(returned: &Value) -> Result<Resp, Failure> {
    let status = returned["status"]
        .as_str()
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|s| (200..600).contains(s))
        .ok_or_else(|| invalid("status must be a string from 200 to 599."))?;
    let mut resp = Resp::new(status);
    resp.reason = returned["statusDescription"].as_str().map(String::from);
    resp.headers = headers_of(&returned["headers"])?;
    if !returned["body"].is_null() {
        resp.body = decoded(&returned["body"], &returned["bodyEncoding"])?;
    }
    Ok(resp)
}

fn response_event(resp: &Resp) -> Value {
    json!({
        "status": resp.status.to_string(),
        "statusDescription": resp.reason.clone().unwrap_or_else(|| reason(resp.status).to_string()),
        "headers": headers_object(&resp.headers),
    })
}

/// The function a behaviour associates with `event_type`.
fn association(behaviour: &Value, event_type: &str) -> Option<Value> {
    list(
        behaviour,
        "LambdaFunctionAssociations",
        "LambdaFunctionAssociation",
    )
    .into_iter()
    .find(|a| a["EventType"] == event_type)
}

impl Exchange<'_> {
    fn request_event(&self, req: &Req) -> Value {
        let mut request = json!({
            "clientIp": self.viewer_ip,
            "headers": headers_object(&req.headers),
            "method": req.method,
            "querystring": req.query,
            "uri": req.uri,
        });
        if request["headers"]["host"].is_null() {
            request["headers"]["host"] = json!([{ "key": "Host", "value": self.domain }]);
        }
        request
    }

    async fn call(
        &self,
        association: &Value,
        event_type: &str,
        cf: Value,
    ) -> Result<Value, Failure> {
        let arn = text(association, "LambdaFunctionARN");
        let mut cf = cf;
        cf["config"] = json!({
            "distributionDomainName": self.domain,
            "distributionId": self.id,
            "eventType": event_type,
            "requestId": self.request_id,
        });
        let payload = Bytes::from(json!({ "Records": [{ "cf": cf }] }).to_string());
        let failed = |why: &str| {
            Failure::edge(
                503,
                format!("The Lambda function associated with the CloudFront distribution is invalid or could not run. {why}"),
            )
        };
        let outcome = Functions::of(&self.cf.host)
            .invoke_target("aws:lambda", self.ctx, arn, payload)
            .await
            .ok_or_else(|| failed("The function does not exist."))?;
        for line in outcome.logs.lines() {
            super::log_line(arn, line);
        }
        if outcome.error.is_some() {
            return Err(failed(&String::from_utf8_lossy(&outcome.payload)));
        }
        serde_json::from_slice::<Value>(&outcome.payload)
            .ok()
            .filter(Value::is_object)
            .ok_or_else(|| invalid("The function must return a request or a response object."))
    }

    /// Runs a viewer-request or origin-request function. A response ends the request there.
    pub(super) async fn on_request(
        &self,
        behaviour: &Value,
        event_type: &str,
        req: &mut Req,
        origin: Option<&mut Value>,
    ) -> Result<Option<Resp>, Failure> {
        let Some(association) = association(behaviour, event_type) else {
            return Ok(None);
        };
        let viewer = event_type == "viewer-request";
        let mut request = self.request_event(req);
        let include_body = truthy(&association["IncludeBody"]);
        if include_body {
            let limit = if viewer { VIEWER_BODY } else { ORIGIN_BODY };
            let shown = &req.body[..req.body.len().min(limit)];
            request["body"] = json!({
                "action": "read-only",
                "data": B64.encode(shown),
                "encoding": "base64",
                "inputTruncated": shown.len() < req.body.len(),
            });
        }
        if let Some(origin) = origin.as_deref() {
            request["origin"] = origin_object(origin);
        }
        let before = headers_of(&request["headers"])?;
        let returned = self
            .call(
                &association,
                event_type,
                json!({ "request": request.clone() }),
            )
            .await?;
        if !returned["status"].is_null() {
            let resp = response_of(&returned)?;
            check("viewer-response", &Headers::default(), &resp.headers)?;
            let limit = if viewer {
                VIEWER_RESPONSE
            } else {
                ORIGIN_RESPONSE
            };
            let size: usize = resp.headers.0.iter().map(|(k, v)| k.len() + v.len()).sum();
            if size + resp.body.len() > limit {
                return Err(invalid("The generated response is too large."));
            }
            return Ok(Some(resp));
        }
        if returned["method"] != request["method"] {
            return Err(invalid("The request method cannot be changed."));
        }
        let uri = returned["uri"]
            .as_str()
            .filter(|u| u.starts_with('/') && !u.contains(['\r', '\n', ' ', '?', '#']))
            .ok_or_else(|| invalid("uri must start with / and have no query string."))?;
        let headers = headers_of(&returned["headers"])?;
        check(event_type, &before, &headers)?;
        req.uri = uri.to_string();
        req.query = returned["querystring"]
            .as_str()
            .ok_or_else(|| invalid("querystring must be a string."))?
            .to_string();
        req.headers = headers;
        let body = &returned["body"];
        if include_body && body["action"] == "replace" {
            req.body = decoded(&body["data"], &body["encoding"])?;
        }
        if let Some(origin) = origin {
            let changed = &returned["origin"];
            if !changed.is_null() && *changed != request["origin"] {
                apply_origin(origin, changed)?;
            }
        }
        Ok(None)
    }

    /// Runs an origin-response or viewer-response function on `resp`.
    pub(super) async fn on_response(
        &self,
        behaviour: &Value,
        event_type: &str,
        req: &Req,
        resp: &mut Resp,
    ) -> Result<(), Failure> {
        let Some(association) = association(behaviour, event_type) else {
            return Ok(());
        };
        let mut shown = resp.clone();
        shown.headers.strip_hop_by_hop();
        if let Some(length) = resp.headers.get("content-length") {
            shown.headers.push("content-length", length);
        }
        let event = response_event(&shown);
        let returned = self
            .call(
                &association,
                event_type,
                json!({ "request": self.request_event(req), "response": event.clone() }),
            )
            .await?;
        let mut changed = response_of(&returned)?;
        check(
            event_type,
            &headers_of(&event["headers"])?,
            &changed.headers,
        )?;
        if returned["body"].is_null() {
            changed.body = resp.body.clone();
        }
        *resp = changed;
        Ok(())
    }
}
