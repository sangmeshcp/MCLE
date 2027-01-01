//! Requests to origins: S3 buckets of the emulator, read under their bucket policy, and custom
//! origins on this machine.

use super::config::{list, number, text};
use super::http::{percent_decode, Failure, Headers, Req, Resp};
use super::Exchange;
use bytes::Bytes;
use mcle_cloud_aws::authz::evaluate_documents;
use mcle_cloud_aws::{egress, outbound, targets};
use mcle_sdk::{Body, CloudError, CloudId, Principal};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::Duration;

const HOPS: &str = "x-mcle-cloudfront-hops";
const MAX_HOPS: u32 = 4;

/// The bucket an S3 REST endpoint name stands for.
fn bucket_of(domain: &str) -> Option<&str> {
    let known = [".amazonaws.com", ".localhost", ".localstack.cloud"]
        .iter()
        .any(|s| domain.ends_with(s));
    if !known || domain.contains(".s3-website") {
        return None;
    }
    let at = [".s3.", ".s3-"]
        .iter()
        .filter_map(|m| domain.find(m))
        .min()?;
    Some(&domain[..at])
}

/// Who the distribution reads a bucket as.
enum Reader {
    Anonymous,
    /// Origin access control: the CloudFront service, for this distribution.
    Service,
    /// A legacy origin access identity.
    Identity {
        id: String,
        canonical: String,
    },
}

impl Reader {
    fn named_by(&self, statement: &Value) -> bool {
        let matches = |p: &Value| {
            if p == "*" || any(&p["AWS"], |a| a == "*") {
                return true;
            }
            match self {
                Reader::Anonymous => false,
                Reader::Service => any(&p["Service"], |s| s == "cloudfront.amazonaws.com"),
                Reader::Identity { id, canonical } => {
                    let arn = format!(
                        "arn:aws:iam::cloudfront:user/CloudFront Origin Access Identity {id}"
                    );
                    any(&p["AWS"], |a| a == arn) || any(&p["CanonicalUser"], |c| c == canonical)
                }
            }
        };
        match (statement.get("Principal"), statement.get("NotPrincipal")) {
            (Some(p), _) => matches(p),
            (None, Some(n)) => !matches(n),
            _ => false,
        }
    }
}

fn any(v: &Value, test: impl Fn(&str) -> bool) -> bool {
    match v {
        Value::String(s) => test(s),
        Value::Array(a) => a.iter().any(|x| x.as_str().is_some_and(&test)),
        _ => false,
    }
}

struct Bucket {
    account: String,
    region: String,
    policy: Value,
}

impl Exchange<'_> {
    fn bucket(&self, name: &str) -> Option<Bucket> {
        let arn = format!("arn:aws:s3:::{name}");
        let rec = self
            .cf
            .engine
            .list(&self.ctx.sandbox, "bucket", "")
            .into_iter()
            .find(|r| r.body["BucketArn"] == arn.as_str())?;
        let policy = match &rec.body["Policy"] {
            Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
            v => v.clone(),
        };
        Some(Bucket {
            account: rec.id.split('/').next().unwrap_or_default().to_string(),
            region: rec.body["BucketRegion"]
                .as_str()
                .unwrap_or("us-east-1")
                .to_string(),
            policy,
        })
    }

    fn reader(&self, origin: &Value, req: &Req) -> Result<Reader, Failure> {
        let override_oac = &origin["_oac"];
        let oac_id = text(origin, "OriginAccessControlId");
        let behaviour = if override_oac["enabled"] == false {
            None
        } else if override_oac["enabled"] == true {
            Some(text(override_oac, "signingBehavior").to_string())
        } else if !oac_id.is_empty() {
            let oac = self
                .cf
                .body_of(self.ctx, crate::OAC, oac_id)
                .map_err(|_| Failure::new(502, "The origin access control does not exist."))?;
            Some(text(&oac["Config"], "SigningBehavior").to_string())
        } else {
            None
        };
        match behaviour.as_deref() {
            Some("always") => return Ok(Reader::Service),
            Some("no-override") if req.headers.get("authorization").is_none() => {
                return Ok(Reader::Service)
            }
            _ => {}
        }
        let identity = text(&origin["S3OriginConfig"], "OriginAccessIdentity");
        let Some(id) = identity.rsplit('/').next().filter(|id| !id.is_empty()) else {
            return Ok(Reader::Anonymous);
        };
        let rec = self
            .cf
            .body_of(self.ctx, crate::OAI, id)
            .map_err(|_| Failure::new(502, "The origin access identity does not exist."))?;
        Ok(Reader::Identity {
            id: id.to_string(),
            canonical: text(&rec, "S3CanonicalUserId").to_string(),
        })
    }

    /// Whether the bucket policy lets `reader` perform `action`, whatever `--iam` says.
    fn allowed(&self, bucket: &Bucket, reader: &Reader, action: &str, resource: &str) -> bool {
        let statements: Vec<Value> = match &bucket.policy["Statement"] {
            Value::Array(a) => a.clone(),
            s @ Value::Object(_) => vec![s.clone()],
            _ => Vec::new(),
        }
        .into_iter()
        .filter(|s| reader.named_by(s))
        .collect();
        let mut context = BTreeMap::from([("aws:SecureTransport".to_string(), "true".to_string())]);
        if matches!(reader, Reader::Service) {
            context.insert("aws:SourceArn".into(), self.arn.clone());
            context.insert("aws:SourceAccount".into(), self.account.clone());
            context.insert(
                "aws:PrincipalServiceName".into(),
                "cloudfront.amazonaws.com".into(),
            );
        }
        let document = [(
            "bucket-policy".to_string(),
            json!({ "Statement": statements }),
        )];
        evaluate_documents(&document, action, Some(resource), &context).is_allow()
    }

    async fn s3(&self, name: &str, origin: &Value, req: &Req) -> Result<Resp, Failure> {
        if !matches!(req.method.as_str(), "GET" | "HEAD") {
            return Err(Failure::new(
                403,
                "MCLE: only GET and HEAD reach an S3 origin.",
            ));
        }
        let path = format!("{}{}", text(origin, "OriginPath"), req.uri);
        let key = percent_decode(path.trim_start_matches('/'));
        let Some(bucket) = self.bucket(name) else {
            return Ok(s3_error(
                404,
                "NoSuchBucket",
                "The specified bucket does not exist",
            ));
        };
        let reader = self.reader(origin, req)?;
        let denied = || s3_error(403, "AccessDenied", "Access Denied");
        let resource = format!("arn:aws:s3:::{name}/{key}");
        if key.is_empty() || !self.allowed(&bucket, &reader, "s3:GetObject", &resource) {
            return Ok(denied());
        }
        let op = if req.method == "HEAD" {
            "HeadObject"
        } else {
            "GetObject"
        };
        let mut call = targets::Call::new("s3", op, Value::Null);
        call.path.push(("Bucket".into(), name.into()));
        call.path.push(("Key".into(), key));
        if let Some(range) = req.headers.get("range") {
            call.headers.push(("range".into(), range.into()));
        }
        // The bucket policy was judged above, as CloudFront would be. The read itself is made
        // as the bucket's account, which IAM enforcement lets through.
        let principal = Principal {
            cloud: Some(CloudId::AWS),
            id: format!("arn:aws:iam::{}:root", bucket.account),
            kind: "root".into(),
            access_key: None,
            account: Some(bucket.account.clone()),
            region: Some(bucket.region.clone()),
            claims: Value::Null,
        };
        let who = targets::As {
            sandbox: &self.ctx.sandbox,
            principal,
            origin: targets::resource_id(&self.arn),
            depth: 1,
        };
        let at = format!("arn:aws:s3:{}:{}:{name}", bucket.region, bucket.account);
        match targets::invoke(&self.cf.host, who, &at, call).await {
            Ok(out) => {
                let mut resp = Resp::new(out.status);
                resp.headers = Headers::from(out.headers.clone());
                if let Body::Bytes { content_type, .. } | Body::Text { content_type, .. } =
                    &out.body
                {
                    if !content_type.is_empty() {
                        resp.headers.set("content-type", content_type.clone());
                    }
                }
                resp.body = targets::response_bytes(&out);
                resp.headers.set("server", "AmazonS3");
                Ok(resp)
            }
            // S3 does not say that a key is missing to one who may not list the bucket.
            Err(e)
                if e.http_status == 404
                    && !self.allowed(
                        &bucket,
                        &reader,
                        "s3:ListBucket",
                        &format!("arn:aws:s3:::{name}"),
                    ) =>
            {
                Ok(denied())
            }
            Err(e) => Ok(s3_failure(&e)),
        }
    }

    async fn custom(&self, origin: &Value, req: &Req) -> Result<Resp, Failure> {
        let domain = text(origin, "DomainName");
        let config = &origin["CustomOriginConfig"];
        let policy = match text(config, "OriginProtocolPolicy") {
            "https-only" => "https",
            "match-viewer" if self.secure => "https",
            _ => "http",
        };
        let port = number(
            &config[if policy == "https" {
                "HTTPSPort"
            } else {
                "HTTPPort"
            }],
        )
        .unwrap_or(if policy == "https" { 443 } else { 80 });
        let mut url = format!(
            "{policy}://{domain}:{port}{}{}",
            text(origin, "OriginPath"),
            req.uri
        );
        if !req.query.is_empty() {
            url.push('?');
            url.push_str(&req.query);
        }
        let mut target = egress::target(&url, &self.ctx.public_base_url)
            .map_err(|why| Failure::new(502, format!("MCLE: {why}")))?;
        let mut headers = req.headers.clone();
        if let Some(host) = headers.get("host") {
            target.authority = host.to_string();
            headers.remove("host");
        }
        let hops = self.hops + 1;
        if hops > MAX_HOPS {
            return Err(Failure::new(
                502,
                "The origins of the distribution form a loop.",
            ));
        }
        headers.set(HOPS, hops.to_string());
        headers.set("content-length", req.body.len().to_string());
        let timeout = Duration::from_secs(
            number(&config["OriginReadTimeout"])
                .unwrap_or(30)
                .clamp(1, 180),
        );
        let sent = outbound::send(&target, &req.method, &headers.0, req.body.clone(), timeout);
        let r = sent.await.map_err(|e| {
            if e == "timed out" {
                Failure::new(504, "The origin did not answer in time.")
            } else {
                Failure::new(
                    502,
                    format!("CloudFront could not connect to the origin: {e}"),
                )
            }
        })?;
        let mut resp = Resp::new(r.status);
        resp.headers = Headers::from(r.headers);
        resp.headers.strip_hop_by_hop();
        resp.body = r.body;
        Ok(resp)
    }

    /// Sends `req` to one origin, with the origin's path and custom headers.
    pub(super) async fn fetch(&self, origin: &Value, req: &Req) -> Result<Resp, Failure> {
        let mut req = req.clone();
        for h in list(origin, "CustomHeaders", "OriginCustomHeader") {
            req.headers.set(
                &text(&h, "HeaderName").to_ascii_lowercase(),
                text(&h, "HeaderValue"),
            );
        }
        let domain = text(origin, "DomainName").to_ascii_lowercase();
        match bucket_of(&domain) {
            Some(bucket) => self.s3(bucket, origin, &req).await,
            None => self.custom(origin, &req).await,
        }
    }
}

fn s3_error(status: u16, code: &str, message: &str) -> Resp {
    let mut resp = Resp::new(status);
    resp.headers.push("content-type", "application/xml");
    resp.headers.push("server", "AmazonS3");
    resp.body = Bytes::from(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error><Code>{code}</Code><Message>{message}</Message></Error>"
    ));
    resp
}

fn s3_failure(e: &CloudError) -> Resp {
    let (code, message) = targets::error_text(e);
    s3_error(e.http_status, &code, &message)
}
