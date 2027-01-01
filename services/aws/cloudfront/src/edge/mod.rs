//! Serves a distribution: cache behaviour, edge functions, cache, origins and error pages, in
//! the order CloudFront applies them.

mod cache;
pub(crate) mod config;
mod events;
pub(crate) mod http;
mod lambda;
mod origin;
mod policy;

use crate::{jsfn, rules, CloudFront};
use bytes::Bytes;
use config::{list, number, strings, text, truthy, Forward, Origins};
use http::{join_query, query_pairs, Failure, Headers, Req, Resp};
use mcle_cloud_aws::cloudfront as adapter;
use mcle_sdk::{Body, CloudError, OpInput, OpOutput, RequestContext, Scope};
use serde_json::{json, Value};

pub(crate) use cache::invalidate;

const CACHEABLE_ERRORS: [u16; 11] = [400, 403, 404, 405, 414, 416, 500, 501, 502, 503, 504];
const POP: &str = "MCLE1-C1";

/// One viewer request and the distribution that answers it.
pub(crate) struct Exchange<'a> {
    cf: &'a CloudFront,
    ctx: &'a RequestContext,
    /// The distribution's configuration.
    config: Value,
    id: String,
    arn: String,
    account: String,
    domain: String,
    request_id: String,
    secure: bool,
    viewer_ip: String,
    /// The `CloudFront-*` headers this viewer would be given.
    facts: Headers,
    hops: u32,
}

/// Where the answer came from, as `X-Cache` says it.
#[derive(Clone, Copy, PartialEq)]
enum How {
    Hit,
    Miss,
    Error,
    FunctionGenerated,
    LambdaGenerated,
}

impl How {
    fn label(self) -> &'static str {
        match self {
            How::Hit => "Hit",
            How::Miss => "Miss",
            How::Error => "Error",
            How::FunctionGenerated => "FunctionGeneratedResponse",
            How::LambdaGenerated => "LambdaGeneratedResponse",
        }
    }
}

struct Answer {
    resp: Resp,
    how: How,
    age: Option<u64>,
}

impl Answer {
    fn new(resp: Resp, how: How) -> Self {
        Answer {
            resp,
            how,
            age: None,
        }
    }
}

/// The origins to try for one request, and the statuses that move on to the next.
struct Route {
    origins: Vec<Value>,
    failover: Vec<u64>,
}

/// The change a helper of the `cloudfront` module asked for, applied to an origin.
fn overridden(mut origin: Value, change: &Value) -> Value {
    if !change.is_object() {
        return origin;
    }
    if let Some(d) = change["domainName"].as_str() {
        origin["DomainName"] = json!(d);
    }
    if let Some(p) = change["originPath"].as_str() {
        origin["OriginPath"] = json!(p);
    }
    if let Some(headers) = change["customHeaders"].as_object() {
        let all: Vec<Value> = headers
            .iter()
            .map(|(k, v)| json!({ "HeaderName": k, "HeaderValue": v }))
            .collect();
        origin["CustomHeaders"] = json!({ "Items": { "OriginCustomHeader": all } });
    }
    let custom = &change["customOriginConfig"];
    if custom.is_object() {
        let protocol = format!("{}-only", custom["protocol"].as_str().unwrap_or("http"));
        origin["CustomOriginConfig"]["HTTPPort"] = custom["port"].clone();
        origin["CustomOriginConfig"]["HTTPSPort"] = custom["port"].clone();
        origin["CustomOriginConfig"]["OriginProtocolPolicy"] = json!(protocol);
    }
    if !change["timeouts"]["readTimeout"].is_null() {
        origin["CustomOriginConfig"]["OriginReadTimeout"] =
            change["timeouts"]["readTimeout"].clone();
    }
    if change["originAccessControlConfig"].is_object() {
        origin["_oac"] = change["originAccessControlConfig"].clone();
    }
    if let Some(h) = change["hostHeader"].as_str() {
        origin["_host"] = json!(h);
    }
    origin
}

impl Exchange<'_> {
    /// The origins of a behaviour, or those a viewer-request function chose.
    fn route(&self, behaviour: &Value, choice: &Value) -> Result<Route, Failure> {
        let missing = || Failure::new(502, "The distribution has no such origin.");
        let origin = |id: &str| config::origin(&self.config, id).ok_or_else(missing);
        if let Some(group) = choice.get("createRequestOriginGroup") {
            let origins = group["originIds"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|m| {
                    let id = m["originId"].as_str().unwrap_or_default();
                    Ok(overridden(origin(id)?, &m["originOverrides"]))
                })
                .collect::<Result<_, Failure>>()?;
            let failover = match group["failoverCriteria"]["statusCodes"].as_array() {
                Some(codes) => codes.iter().filter_map(Value::as_u64).collect(),
                None => vec![500, 502, 503, 504],
            };
            return Ok(Route { origins, failover });
        }
        if let Some(chosen) = choice.get("selectRequestOriginById") {
            let id = chosen["originId"].as_str().unwrap_or_default();
            return Ok(Route {
                origins: vec![overridden(origin(id)?, &chosen["originOverrides"])],
                failover: Vec::new(),
            });
        }
        let target = config::target(&self.config, text(behaviour, "TargetOriginId"));
        let mut route = Route {
            origins: target
                .origins
                .iter()
                .map(|id| origin(id))
                .collect::<Result<_, _>>()?,
            failover: target.failover,
        };
        if let Some(change) = choice.get("updateRequestOrigin") {
            route.origins.truncate(1);
            route.failover.clear();
            route.origins = route
                .origins
                .into_iter()
                .map(|o| overridden(o, change))
                .collect();
        }
        if route.origins.is_empty() {
            return Err(missing());
        }
        Ok(route)
    }

    /// The `…Config` of the policy a behaviour names in `field`, null when it names none.
    fn policy(&self, behaviour: &Value, field: &str, kind: crate::Kind) -> Result<Value, Failure> {
        let id = text(behaviour, field);
        if id.is_empty() {
            return Ok(Value::Null);
        }
        self.cf
            .body_of(self.ctx, kind, id)
            .map(|b| b["Config"].clone())
            .map_err(|_| Failure::new(502, format!("The policy {id} does not exist.")))
    }

    /// The headers and query string that go on to the origin.
    fn origin_request(&self, req: &Req, forward: &Origins) -> Req {
        let mut headers = Headers::default();
        for (name, value) in &req.headers.0 {
            if name == "host" || name == "cookie" {
                continue;
            }
            // Range passes through whatever the policies say.
            if forward.header(name) || name == "range" {
                headers.push(name, value.clone());
            }
        }
        if forward.header("host") {
            if let Some(host) = req.headers.get("host") {
                headers.push("host", host);
            }
        }
        for (name, value) in &self.facts.0 {
            if forward.cloudfront_header(name) && headers.get(name).is_none() {
                headers.push(name, value.clone());
            }
        }
        let cookies: Vec<&str> = req
            .headers
            .all("cookie")
            .flat_map(|c| c.split(';'))
            .map(str::trim)
            .filter(|c| forward.cookie(c.split('=').next().unwrap_or_default()))
            .collect();
        if !cookies.is_empty() {
            headers.push("cookie", cookies.join("; "));
        }
        headers.strip_hop_by_hop();
        if headers.get("user-agent").is_none() {
            headers.push("user-agent", "Amazon CloudFront");
        }
        let chain = match req.headers.get("x-forwarded-for") {
            Some(before) => format!("{before}, {}", self.viewer_ip),
            None => self.viewer_ip.clone(),
        };
        headers.set("x-forwarded-for", chain);
        headers.set("via", format!("1.1 {} (CloudFront)", self.domain));
        headers.set("x-amz-cf-id", self.request_id.clone());
        let mut query = query_pairs(&req.query);
        query.retain(|(k, _)| forward.query(k));
        let write = !matches!(req.method.as_str(), "GET" | "HEAD" | "OPTIONS");
        if write {
            for name in ["content-type", "authorization"] {
                if let (None, Some(v)) = (headers.get(name), req.headers.get(name)) {
                    headers.push(name, v);
                }
            }
        }
        Req {
            method: req.method.clone(),
            uri: req.uri.clone(),
            query: join_query(&query),
            headers,
            body: if write {
                req.body.clone()
            } else {
                Bytes::new()
            },
        }
    }

    /// One origin, with the origin-facing Lambda@Edge functions around it. The flag says that
    /// a function answered instead.
    async fn attempt(
        &self,
        behaviour: &Value,
        origin: &Value,
        req: &Req,
    ) -> Result<(Resp, bool), Failure> {
        let mut origin = origin.clone();
        let mut req = req.clone();
        if req.headers.get("host").is_none() || origin["_host"].is_string() {
            let host = origin["_host"]
                .as_str()
                .unwrap_or_else(|| text(&origin, "DomainName"))
                .to_string();
            req.headers.set("host", host);
        }
        if let Some(resp) = self
            .on_request(behaviour, "origin-request", &mut req, Some(&mut origin))
            .await?
        {
            return Ok((resp, true));
        }
        let mut resp = self.fetch(&origin, &req).await?;
        self.on_response(behaviour, "origin-response", &req, &mut resp)
            .await?;
        Ok((resp, false))
    }

    /// The answer of the cache, or else of the origins.
    async fn obtain(
        &self,
        behaviour: &Value,
        req: &Req,
        choice: &Value,
    ) -> Result<Answer, Failure> {
        let cache_policy = self.policy(behaviour, "CachePolicyId", crate::CACHE_POLICY)?;
        let request_policy = self.policy(
            behaviour,
            "OriginRequestPolicyId",
            crate::ORIGIN_REQUEST_POLICY,
        )?;
        let caching = config::caching(behaviour, &cache_policy);
        let forward = Origins::new(caching.key.clone(), &request_policy);
        let origin_req = self.origin_request(req, &forward);
        let cached_methods = strings(&behaviour["AllowedMethods"], "CachedMethods", "Method");
        let cacheable = match req.method.as_str() {
            "GET" | "HEAD" => true,
            m => cached_methods.iter().any(|c| c == m),
        } && caching.max > 0;
        let (key_query, key_values) = self.key_values(req, &caching.key);
        let key = cache::Key {
            distribution: &self.id,
            behaviour: text(behaviour, "PathPattern"),
            method: if req.method == "HEAD" {
                "GET"
            } else {
                &req.method
            },
            uri: &req.uri,
            query: &key_query,
            values: &key_values,
        };
        let sb = &self.ctx.sandbox;
        if cacheable {
            if let Some((resp, age)) = cache::get(&self.cf.host, sb, &key) {
                let how = if resp.status >= 400 {
                    How::Error
                } else {
                    How::Hit
                };
                return Ok(Answer {
                    resp,
                    how,
                    age: Some(age),
                });
            }
        }
        let route = self.route(behaviour, choice)?;
        let retried = matches!(req.method.as_str(), "GET" | "HEAD" | "OPTIONS");
        let mut outcome = self
            .attempt(behaviour, &route.origins[0], &origin_req)
            .await;
        for origin in route.origins.iter().skip(1) {
            let status = match &outcome {
                Ok((_, true)) => break,
                Ok((r, false)) => r.status,
                Err(f) => f.status,
            };
            // A function that failed is not the origin failing.
            let edge = matches!(&outcome, Err(f) if f.edge);
            let listed = outcome.is_err() || route.failover.contains(&u64::from(status));
            if !retried || edge || !listed {
                break;
            }
            outcome = self.attempt(behaviour, origin, &origin_req).await;
        }
        let (resp, generated) = outcome?;
        if cacheable && req.method != "HEAD" && !matches!(resp.status, 206 | 304) {
            let now = self.cf.host.clock.now().unix_timestamp();
            let ttl = if resp.status < 400 {
                cache::ttl(&resp, caching.min, caching.default, caching.max, now)
            } else if CACHEABLE_ERRORS.contains(&resp.status) {
                let floor = self
                    .error_rule(resp.status)
                    .and_then(|r| number(&r["ErrorCachingMinTTL"]))
                    .unwrap_or(10);
                cache::ttl(&resp, 0, 0, caching.max, now).max(floor)
            } else {
                0
            };
            cache::put(&self.cf.host, sb, &key, &resp, ttl);
        }
        let how = match (generated, resp.status >= 400) {
            (true, _) => How::LambdaGenerated,
            (false, true) => How::Error,
            (false, false) => How::Miss,
        };
        Ok(Answer::new(resp, how))
    }

    /// The parts of the request the cache policy makes part of the key.
    fn key_values(&self, req: &Req, key: &Forward) -> (String, String) {
        let mut query = query_pairs(&req.query);
        query.retain(|(k, _)| key.query.has(k));
        query.sort_unstable();
        let mut values: Vec<String> = req
            .headers
            .0
            .iter()
            .filter(|(k, _)| k != "cookie" && key.headers.has(k))
            .map(|(k, v)| format!("{k}:{v}"))
            .chain(
                self.facts
                    .0
                    .iter()
                    .filter(|(k, _)| key.cloudfront.iter().any(|n| n == k) || key.headers.has(k))
                    .map(|(k, v)| format!("{k}:{v}")),
            )
            .chain(
                req.headers
                    .all("cookie")
                    .flat_map(|c| c.split(';'))
                    .map(str::trim)
                    .filter(|c| key.cookies.has(c.split('=').next().unwrap_or_default()))
                    .map(|c| format!("cookie:{c}")),
            )
            .collect();
        values.sort_unstable();
        (join_query(&query), values.join("\n"))
    }

    fn error_rule(&self, status: u16) -> Option<Value> {
        crate::items(&self.config["CustomErrorResponses"], "CustomErrorResponse")
            .into_iter()
            .find(|r| number(&r["ErrorCode"]) == Some(u64::from(status)))
    }

    /// Replaces an error with the page configured for it.
    async fn error_page(&self, req: &Req, answer: Answer) -> Answer {
        let Some(rule) = self.error_rule(answer.resp.status) else {
            return answer;
        };
        let path = text(&rule, "ResponsePagePath");
        let Some(code) = number(&rule["ResponseCode"]).filter(|_| !path.is_empty()) else {
            return answer;
        };
        let mut page = req.clone();
        page.method = if req.method == "HEAD" { "HEAD" } else { "GET" }.into();
        page.uri = path.to_string();
        page.query = String::new();
        page.headers.remove("range");
        page.headers.remove("if-none-match");
        let behaviour = config::behaviour(&self.config, path);
        match self.obtain(&behaviour, &page, &Value::Null).await {
            Ok(mut found) if found.resp.status < 400 => {
                found.resp.status = code as u16;
                found.resp.reason = None;
                found
            }
            _ => answer,
        }
    }

    /// Runs the CloudFront Function a behaviour associates with `event_type`, if any.
    async fn function(
        &self,
        behaviour: &Value,
        event_type: &str,
        req: &Req,
        resp: Option<&Resp>,
    ) -> Result<Option<(Value, rules::Returned, Value)>, Failure> {
        let Some(arn) = list(behaviour, "FunctionAssociations", "FunctionAssociation")
            .into_iter()
            .find(|a| a["EventType"] == event_type)
            .map(|a| text(&a, "FunctionARN").to_string())
        else {
            return Ok(None);
        };
        let name = arn.rsplit('/').next().unwrap_or_default();
        let failed = |why: String| {
            Failure::new(
                503,
                format!("The CloudFront function {name} is invalid or could not run. {why}"),
            )
        };
        let rec = self
            .cf
            .function_record(self.ctx, name)
            .map_err(|e| failed(e.message))?;
        let live = CloudFront::stage(&rec, "LIVE").map_err(|e| failed(e.message))?;
        let code = crate::testfn::decoded(live).ok_or_else(|| failed(String::new()))?;
        let stage = &live["Config"];
        let kvs = crate::testfn::associated_store(stage).map_or(Value::Null, |a| {
            jsfn::key_value_store(&self.cf.host, self.ctx, &a)
        });
        let mut viewed = req.clone();
        for (name, value) in &self.viewer_headers(behaviour)?.0 {
            viewed.headers.set(name, value.clone());
        }
        let mut event = json!({
            "version": "1.0",
            "context": {
                "distributionDomainName": self.domain,
                "distributionId": self.id,
                "eventType": event_type,
                "requestId": self.request_id,
            },
            "viewer": { "ip": self.viewer_ip },
            "request": events::request_object(&viewed),
        });
        if let Some(resp) = resp {
            event["response"] = events::response_object(resp);
        }
        let origins = config::origin_ids(&self.config);
        let ran = jsfn::run(
            &self.cf.host,
            jsfn::Run {
                code: &code,
                runtime: text(stage, "Runtime"),
                event: &event,
                kvs,
                origins: Some(&origins),
            },
        )
        .await
        .map_err(|e| Failure::new(503, e.message))?;
        for line in &ran.logs {
            log_line(name, line);
        }
        let returned = ran
            .result
            .and_then(|v| rules::check_returned(&event, v))
            .map_err(failed)?;
        Ok(Some((event, returned, ran.origin)))
    }

    /// The `CloudFront-*` headers a viewer-request function sees: those the policies name.
    fn viewer_headers(&self, behaviour: &Value) -> Result<Headers, Failure> {
        let cache_policy = self.policy(behaviour, "CachePolicyId", crate::CACHE_POLICY)?;
        let request_policy = self.policy(
            behaviour,
            "OriginRequestPolicyId",
            crate::ORIGIN_REQUEST_POLICY,
        )?;
        let forward = Origins::new(
            config::caching(behaviour, &cache_policy).key,
            &request_policy,
        );
        Ok(Headers(
            self.facts
                .0
                .iter()
                .filter(|(name, _)| forward.cloudfront_header(name))
                .cloned()
                .collect(),
        ))
    }

    fn check_access(&self, behaviour: &Value, req: &Req) -> Result<Option<Resp>, Failure> {
        match text(behaviour, "ViewerProtocolPolicy") {
            "https-only" if !self.secure => {
                return Err(Failure::new(403, "This distribution only accepts HTTPS."))
            }
            "redirect-to-https" if !self.secure => {
                if !matches!(req.method.as_str(), "GET" | "HEAD") {
                    return Err(Failure::new(403, "This distribution only accepts HTTPS."));
                }
                let host = req.headers.get("host").unwrap_or(&self.domain);
                let mut location = format!("https://{host}{}", req.uri);
                if !req.query.is_empty() {
                    location = format!("{location}?{}", req.query);
                }
                let mut resp = Resp::new(301);
                resp.headers.push("location", location);
                return Ok(Some(resp));
            }
            _ => {}
        }
        let mut allowed = strings(behaviour, "AllowedMethods", "Method");
        if allowed.is_empty() {
            allowed = vec!["GET".into(), "HEAD".into()];
        }
        if !allowed.contains(&req.method) {
            return Err(Failure::new(
                403,
                "This distribution is not configured to allow the HTTP request method that was used for this request.",
            ));
        }
        let geo = &self.config["Restrictions"]["GeoRestriction"];
        if let Some(country) = self.facts.get("cloudfront-viewer-country") {
            let listed = strings(
                &json!({ "Locations": geo.clone() }),
                "Locations",
                "Location",
            )
            .iter()
            .any(|l| l.eq_ignore_ascii_case(country));
            let blocked = match text(geo, "RestrictionType") {
                "blacklist" => listed,
                "whitelist" => !listed,
                _ => false,
            };
            if blocked {
                return Err(Failure::new(
                    403,
                    "The Amazon CloudFront distribution is configured to block access from your country.",
                ));
            }
        }
        if truthy(&behaviour["TrustedKeyGroups"]["Enabled"])
            || truthy(&behaviour["TrustedSigners"]["Enabled"])
        {
            return Err(Failure::new(
                403,
                "MCLE: signed URLs and signed cookies are not verified, so protected content is not served.",
            ));
        }
        Ok(None)
    }

    /// Viewer request to viewer response.
    async fn answer(&self, mut req: Req) -> Result<Answer, Failure> {
        let behaviour = config::behaviour(&self.config, &req.uri);
        if let Some(redirect) = self.check_access(&behaviour, &req)? {
            return Ok(Answer::new(redirect, How::Miss));
        }
        let mut choice = Value::Null;
        if let Some((event, returned, origin)) = self
            .function(&behaviour, "viewer-request", &req, None)
            .await?
        {
            choice = origin;
            match returned {
                rules::Returned::Response(r) => {
                    return Ok(Answer::new(events::generated(&r), How::FunctionGenerated))
                }
                rules::Returned::Request(r) => {
                    events::apply_request(&mut req, &event["request"], &r);
                }
            }
        }
        if let Some(resp) = self
            .on_request(&behaviour, "viewer-request", &mut req, None)
            .await?
        {
            return Ok(Answer::new(resp, How::LambdaGenerated));
        }
        let root = text(&self.config, "DefaultRootObject");
        let mut to_origin = req.clone();
        if to_origin.uri == "/" && !root.is_empty() {
            to_origin.uri = format!("/{}", root.trim_start_matches('/'));
        }
        let obtained = match self.obtain(&behaviour, &to_origin, &choice).await {
            Ok(a) => a,
            Err(f) => Answer::new(f.page(&self.request_id), How::Error),
        };
        let mut answer = if obtained.resp.status >= 400 && obtained.how != How::LambdaGenerated {
            self.error_page(&to_origin, obtained).await
        } else {
            obtained
        };
        let policy = self.policy(
            &behaviour,
            "ResponseHeadersPolicyId",
            crate::RESPONSE_HEADERS_POLICY,
        )?;
        if !policy.is_null() {
            policy::apply(&policy, &req, &mut answer.resp);
        }
        // Viewer-response functions are not run for errors.
        if answer.resp.status < 400 && answer.how != How::Error {
            if let Some((event, rules::Returned::Response(r), _)) = self
                .function(&behaviour, "viewer-response", &req, Some(&answer.resp))
                .await?
            {
                events::apply_response(&mut answer.resp, &event["response"], &r);
            }
            self.on_response(&behaviour, "viewer-response", &req, &mut answer.resp)
                .await?;
        }
        let etag = answer.resp.headers.get("etag");
        if answer.resp.status == 200 && etag.is_some() && req.headers.get("if-none-match") == etag {
            answer.resp.status = 304;
            answer.resp.body = Bytes::new();
        }
        Ok(answer)
    }
}

/// A function's `console.log`, which CloudFront would send to CloudWatch Logs.
fn log_line(function: &str, line: &str) {
    eprintln!("cloudfront function {function}: {line}");
}

fn output(answer: Answer, x_request_id: &str, domain: &str) -> OpOutput {
    let Answer { mut resp, how, age } = answer;
    resp.headers.strip_hop_by_hop();
    resp.headers.remove("x-amzn-requestid");
    resp.headers
        .set("x-cache", format!("{} from cloudfront", how.label()));
    resp.headers
        .set("via", format!("1.1 {domain} (CloudFront)"));
    resp.headers.set("x-amz-cf-id", x_request_id);
    resp.headers.set("x-amz-cf-pop", POP);
    if let Some(age) = age {
        resp.headers.set("age", age.to_string());
    }
    let content_type = resp
        .headers
        .get("content-type")
        .unwrap_or_default()
        .to_string();
    resp.headers.remove("content-type");
    let mut out = OpOutput::empty(resp.status);
    out.headers = resp.headers.0;
    out.body = Body::Bytes {
        content_type,
        data: resp.body,
    };
    out
}

impl CloudFront {
    /// A viewer's request to a distribution's domain name or alias.
    pub(crate) async fn serve(
        &self,
        ctx: &RequestContext,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let rest = input.path.strip_prefix(adapter::PREFIX).unwrap_or_default();
        let (name, uri) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let request_id = format!("{}==", self.host.ids.alnum(54));
        let refused = |status: u16, message: &str| {
            let page = Failure::new(status, message).page(&request_id);
            Ok(output(Answer::new(page, How::Error), &request_id, name))
        };
        let Some(record) = adapter::find(&self.host, &ctx.sandbox, name) else {
            return refused(403, "Bad request. No distribution answers to this name.");
        };
        let config = record.body["Config"].clone();
        if !truthy(&config["Enabled"]) {
            return refused(403, "The distribution is disabled.");
        }
        let mut headers = Headers::from(input.headers.iter().cloned());
        // These are the adapter's and the emulator's, not the viewer's.
        let query = headers
            .get(adapter::RAW_QUERY)
            .unwrap_or_default()
            .to_string();
        let hops = headers
            .get("x-mcle-cloudfront-hops")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        headers.0.retain(|(k, _)| !k.starts_with("x-mcle-"));
        // A test says where its viewer is by sending CloudFront's own headers.
        let mut facts = Headers(
            headers
                .0
                .iter()
                .filter(|(k, _)| k.starts_with("cloudfront-"))
                .cloned()
                .collect(),
        );
        headers.0.retain(|(k, _)| !k.starts_with("cloudfront-"));
        let secure = ctx.public_base_url.starts_with("https://");
        let viewer_ip = facts
            .get("cloudfront-viewer-address")
            .map(|a| a.rsplit_once(':').map_or(a, |(ip, _)| ip).to_string())
            .or_else(|| {
                headers
                    .get("x-forwarded-for")
                    .and_then(|v| v.split(',').next())
                    .map(|v| v.trim().to_string())
            })
            .unwrap_or_else(|| "127.0.0.1".into());
        let agent = headers.get("user-agent").unwrap_or_default();
        let mobile = ["Mobi", "Android", "iPhone"]
            .iter()
            .any(|m| agent.contains(m));
        let tablet = ["iPad", "Tablet"].iter().any(|m| agent.contains(m));
        for (name, value) in [
            ("cloudfront-viewer-address", format!("{viewer_ip}:50000")),
            ("cloudfront-viewer-http-version", "1.1".to_string()),
            (
                "cloudfront-forwarded-proto",
                if secure { "https" } else { "http" }.to_string(),
            ),
            ("cloudfront-is-mobile-viewer", mobile.to_string()),
            ("cloudfront-is-tablet-viewer", tablet.to_string()),
            (
                "cloudfront-is-desktop-viewer",
                (!mobile && !tablet).to_string(),
            ),
            (
                "cloudfront-is-smarttv-viewer",
                agent.contains("SmartTV").to_string(),
            ),
        ] {
            if facts.get(name).is_none() {
                facts.push(name, value);
            }
        }
        let account = record.parent.clone();
        let mut ctx = ctx.clone();
        ctx.scope = Scope::Aws {
            account: account.clone(),
            region: "us-east-1".into(),
        };
        let domain = text(&record.body, "DomainName").to_string();
        let exchange = Exchange {
            cf: self,
            ctx: &ctx,
            config,
            id: text(&record.body, "Id").to_string(),
            arn: text(&record.body, "ARN").to_string(),
            account,
            domain: domain.clone(),
            request_id: request_id.clone(),
            secure,
            viewer_ip,
            facts,
            hops,
        };
        let req = Req {
            method: input.method.clone(),
            uri: uri.to_string(),
            query,
            headers,
            body: input.raw.clone(),
        };
        let answer = exchange
            .answer(req)
            .await
            .unwrap_or_else(|f| Answer::new(f.page(&exchange.request_id), How::Error));
        Ok(output(answer, &request_id, &domain))
    }
}
