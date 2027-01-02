//! What a service that runs a customer's code in a container gives it and takes from it: the
//! credentials of the role it runs as, its files from S3 and its output in CloudWatch Logs.

use crate::sessions;
use crate::targets::{invoke, resource_id, response_bytes, role_principal, As, Call};
use bytes::Bytes;
use mcle_sdk::{CloudError, Host, Principal, SandboxId};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const CREDENTIALS_SECONDS: i64 = 12 * 3600;

/// Who a workload acts as, and where.
#[derive(Clone, Debug)]
pub struct Identity {
    pub sandbox: SandboxId,
    pub account: String,
    pub region: String,
    pub principal: Principal,
    /// The resource the calls are made for.
    pub origin: String,
}

impl Identity {
    /// The session of `role` that `service` (`glue`, `elasticmapreduce`) acts as.
    pub fn of_role(
        sandbox: &SandboxId,
        role: &str,
        service: &str,
        session: &str,
        origin: &str,
    ) -> Identity {
        let mut p = origin.split(':').skip(3);
        let region = p.next().unwrap_or_default().to_string();
        let account = p.next().unwrap_or_default().to_string();
        Identity {
            sandbox: sandbox.clone(),
            principal: role_principal(role, service, session, origin),
            account,
            region,
            origin: origin.to_string(),
        }
    }

    fn who(&self) -> As<'_> {
        As {
            sandbox: &self.sandbox,
            principal: self.principal.clone(),
            origin: resource_id(&self.origin),
            depth: 1,
        }
    }

    fn arn(&self, service: &str, resource: &str) -> String {
        format!(
            "arn:aws:{service}:{}:{}:{resource}",
            self.region, self.account
        )
    }
}

/// The environment of a container that calls MCLE with `role`'s credentials: where MCLE is, the
/// region and, with a role, temporary credentials that work only in this sandbox.
pub fn environment(
    host: &Host,
    identity: &Identity,
    role: Option<&str>,
) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = [
        ("AWS_REGION", identity.region.clone()),
        ("AWS_DEFAULT_REGION", identity.region.clone()),
        ("AWS_ENDPOINT_URL", host.config().public_base_url),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    if let Some(role) = role {
        let account = &identity.account;
        let name = role.rsplit('/').next().unwrap_or(role);
        let session = host.ids.uuid().simple().to_string();
        let mut s = sessions::mint(
            host,
            account,
            &format!("arn:aws:sts::{account}:assumed-role/{name}/{session}"),
            &format!("AROA{}:{session}", host.ids.alnum(16).to_ascii_uppercase()),
            CREDENTIALS_SECONDS,
        );
        s.sandbox = Some(identity.sandbox.0.clone());
        s.role_arn = Some(role.to_string());
        sessions::save(host, &s);
        env.insert("AWS_ACCESS_KEY_ID".into(), s.access_key_id);
        env.insert("AWS_SECRET_ACCESS_KEY".into(), s.secret_access_key);
        env.insert("AWS_SESSION_TOKEN".into(), s.session_token);
    }
    env
}

/// The bytes of `s3://bucket/key`, read as the identity.
pub async fn get_object(
    host: &Host,
    identity: &Identity,
    bucket: &str,
    key: &str,
) -> Result<Bytes, CloudError> {
    let mut call = Call::new("s3", "GetObject", Value::Null);
    call.path.push(("Bucket".into(), bucket.into()));
    call.path.push(("Key".into(), key.into()));
    let arn = identity.arn("s3", "object");
    Ok(response_bytes(
        &invoke(host, identity.who(), &arn, call).await?,
    ))
}

/// The keys under `prefix`, up to `most`.
pub async fn list_keys(
    host: &Host,
    identity: &Identity,
    bucket: &str,
    prefix: &str,
    most: usize,
) -> Result<Vec<String>, CloudError> {
    let mut keys = Vec::new();
    let mut token: Option<String> = None;
    loop {
        let mut call = Call::new("s3", "ListObjectsV2", Value::Null);
        call.path.push(("Bucket".into(), bucket.into()));
        call.query.push(("list-type".into(), "2".into()));
        call.query.push(("prefix".into(), prefix.into()));
        if let Some(t) = token.take() {
            call.query.push(("continuation-token".into(), t));
        }
        let arn = identity.arn("s3", "bucket");
        let out = invoke(host, identity.who(), &arn, call).await?;
        let doc = crate::xml::parse(&response_bytes(&out)).map_err(CloudError::internal)?;
        let list = &doc["ListBucketResult"];
        let contents = match &list["Contents"] {
            Value::Array(a) => a.clone(),
            Value::Null => Vec::new(),
            one => vec![one.clone()],
        };
        keys.extend(
            contents
                .iter()
                .filter_map(|o| o["Key"].as_str().map(str::to_string)),
        );
        token = list["NextContinuationToken"].as_str().map(str::to_string);
        if token.is_none() || keys.len() >= most {
            break;
        }
    }
    keys.truncate(most);
    Ok(keys)
}

pub async fn put_object(
    host: &Host,
    identity: &Identity,
    bucket: &str,
    key: &str,
    content: Bytes,
) -> Result<(), CloudError> {
    let mut call = Call::new("s3", "PutObject", Value::Null);
    call.path.push(("Bucket".into(), bucket.into()));
    call.path.push(("Key".into(), key.into()));
    call.raw = content;
    let arn = identity.arn("s3", "object");
    invoke(host, identity.who(), &arn, call).await.map(|_| ())
}

/// Appends `lines` to a CloudWatch log stream, making the group and stream on the first call.
/// A failure is only logged: a workload does not fail because its output could not be kept.
pub async fn write_log(
    host: &Host,
    identity: &Identity,
    group: &str,
    stream: &str,
    create: bool,
    lines: Vec<String>,
) {
    let arn = identity.arn("logs", &format!("log-group:{group}"));
    let send = |op: &'static str, body: Value| {
        invoke(host, identity.who(), &arn, Call::new("logs", op, body))
    };
    if create {
        // An existing group or stream is not an error.
        let _ = send("CreateLogGroup", json!({"logGroupName": group})).await;
        let body = json!({"logGroupName": group, "logStreamName": stream});
        if let Err(e) = send("CreateLogStream", body).await {
            tracing::debug!("logs: {e}");
        }
    }
    let now = (host.clock.now().unix_timestamp_nanos() / 1_000_000) as u64;
    // Within the limits of one PutLogEvents.
    let mut batches: Vec<Vec<Value>> = vec![Vec::new()];
    let mut size = 0;
    for line in lines {
        let message: String = if line.is_empty() {
            " ".into()
        } else {
            line.chars().take(200_000).collect()
        };
        let full = batches.last().is_some_and(|b| b.len() >= 5000);
        if full || size + message.len() > 900_000 {
            batches.push(Vec::new());
            size = 0;
        }
        size += message.len() + 26;
        if let Some(b) = batches.last_mut() {
            b.push(json!({"timestamp": now, "message": message}));
        }
    }
    for events in batches.into_iter().filter(|b| !b.is_empty()) {
        let body = json!({"logGroupName": group, "logStreamName": stream, "logEvents": events});
        if let Err(e) = send("PutLogEvents", body).await {
            tracing::warn!(group = %group, "logs: {e}");
        }
    }
}
