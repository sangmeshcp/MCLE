//! Calls to the services behind the resource types, made as the requester.

use mcle_cloud_aws::targets::{invoke, resource_id, As, Call};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{Body, CloudError, Host, Principal, SandboxId};
use serde_json::{json, Value};

#[derive(Clone)]
pub(crate) struct Api {
    pub host: Host,
    pub sandbox: SandboxId,
    pub principal: Principal,
    pub account: String,
    pub region: String,
}

impl Api {
    pub fn arn(&self) -> String {
        format!(
            "arn:aws:cloudformation:{}:{}:resource",
            self.region, self.account
        )
    }

    async fn send(&self, call: Call) -> Result<Value, CloudError> {
        let arn = self.arn();
        let op = call.op.clone();
        let who = As {
            sandbox: &self.sandbox,
            principal: self.principal.clone(),
            origin: resource_id(&arn),
            depth: 1,
        };
        let out = invoke(&self.host, who, &arn, call).await?;
        Ok(parsed(&op, out.body))
    }

    pub async fn call(
        &self,
        service: &'static str,
        op: &str,
        body: Value,
    ) -> Result<Value, CloudError> {
        self.send(Call::new(service, op, body)).await
    }

    /// A REST operation with path and query parameters.
    pub async fn rest(
        &self,
        service: &'static str,
        op: &str,
        path: &[(&str, &str)],
        query: &[(&str, &str)],
    ) -> Result<Value, CloudError> {
        let owned = |p: &[(&str, &str)]| {
            p.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let mut call = Call::new(service, op, Value::Null);
        call.path = owned(path);
        call.query = owned(query);
        self.send(call).await
    }

    /// Every item of a paginated list.
    pub async fn pages(
        &self,
        service: &'static str,
        op: &str,
        body: Value,
        field: &str,
        (sent, returned): (&str, &str),
    ) -> Result<Vec<Value>, CloudError> {
        let mut out = Vec::new();
        let mut request = body;
        loop {
            let page = self.call(service, op, request.clone()).await?;
            out.extend(items(&page[field]));
            match page[returned].as_str().filter(|t| !t.is_empty()) {
                Some(token) if request[sent] != token => request[sent] = json!(token),
                _ => return Ok(out),
            }
        }
    }
}

/// A response body as JSON, whatever the service's protocol.
fn parsed(op: &str, body: Body) -> Value {
    match body {
        Body::Json(v) => v,
        Body::Text { data, .. } => match serde_json::from_str(&data) {
            Ok(v) => v,
            Err(_) => xml(op, data.as_bytes()),
        },
        Body::Bytes { data, .. } => {
            serde_json::from_slice(&data).unwrap_or_else(|_| xml(op, &data))
        }
        Body::Empty => Value::Null,
    }
}

fn xml(op: &str, data: &[u8]) -> Value {
    let xml = mcle_cloud_aws::xml::parse(data).unwrap_or(Value::Null);
    match xml.get(format!("{op}Response")) {
        Some(r) => r.get(format!("{op}Result")).cloned().unwrap_or(Value::Null),
        None => xml,
    }
}

/// The members of a list, however the protocol wraps it.
pub(crate) fn items(v: &Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a.clone(),
        Value::Null => Vec::new(),
        Value::String(s) if s.is_empty() => Vec::new(),
        Value::Object(o) if o.len() == 1 && o.contains_key("member") => items(&o["member"]),
        other => vec![other.clone()],
    }
}

pub(crate) fn missing(what: &str) -> CloudError {
    CloudError::not_found(format!("{what} was not found")).with_code("ResourceNotFoundException")
}

/// `None` where the service says there is nothing of that kind.
pub(crate) fn optional(r: Result<Value, CloudError>) -> Result<Option<Value>, CloudError> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
