use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, RequestContext, Scope, Store};
use serde_json::{json, Map, Value};

pub type R<T> = Result<T, CloudError>;

pub fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidRequestException")
}

pub fn missing(message: impl Into<String>) -> CloudError {
    CloudError::not_found(message).with_code("ResourceNotFoundException")
}

pub fn conflict(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::Conflict, message).with_code(code)
}

pub fn exists(message: impl Into<String>) -> CloudError {
    conflict("ResourceAlreadyExistsException", message)
}

/// A name of 1 to `max` characters from `[a-zA-Z0-9:_-]` and `extra`.
pub fn check_name(what: &str, name: &str, max: usize, extra: &str) -> R<()> {
    let ok = !name.is_empty()
        && name.len() <= max
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ":_-".contains(c) || extra.contains(c));
    if !ok {
        return Err(invalid(format!("Invalid {what}: {name:?}")));
    }
    Ok(())
}

/// A request's parts: the scope and the input.
pub struct Req<'a> {
    pub ctx: &'a RequestContext,
    pub input: &'a OpInput,
    pub account: String,
    pub region: String,
}

impl<'a> Req<'a> {
    pub fn new(ctx: &'a RequestContext, input: &'a OpInput) -> Self {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        Req {
            ctx,
            input,
            account,
            region,
        }
    }

    pub fn body(&self) -> &Value {
        &self.input.body
    }

    pub fn arn(&self, resource: &str) -> String {
        format!("arn:aws:iot:{}:{}:{resource}", self.region, self.account)
    }

    pub fn key(&self, name: &str) -> String {
        format!("{}/{}/{name}", self.account, self.region)
    }

    /// A path, query or body value.
    pub fn arg(&self, name: &str) -> Option<String> {
        self.input.lookup(name)
    }

    pub fn required(&self, name: &str) -> R<String> {
        self.arg(name)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| invalid(format!("{name} is required")))
    }

    pub fn flag(&self, name: &str) -> bool {
        match self.input.query(name) {
            Some(v) => v == "true",
            None => self.body()[name] == true,
        }
    }

    pub fn number(&self, name: &str) -> R<Option<i64>> {
        let text = match self.input.query(name) {
            Some(v) => Some(v.to_string()),
            None if self.body()[name].is_null() => None,
            None => Some(self.body()[name].to_string()),
        };
        text.map(|t| {
            t.parse()
                .map_err(|_| invalid(format!("{name} must be a number")))
        })
        .transpose()
    }
}

pub fn load(store: &Store<Value>, req: &Req, name: &str, what: &str) -> R<Value> {
    store
        .get(&req.ctx.sandbox, &req.key(name))
        .ok_or_else(|| missing(format!("{what} {name} does not exist")))
}

pub fn save(store: &Store<Value>, req: &Req, name: &str, value: &Value) -> R<()> {
    store.put(&req.ctx.sandbox, &req.key(name), value)
}

/// Every record of the caller's account and region, by name.
pub fn all(store: &Store<Value>, req: &Req) -> Vec<(String, Value)> {
    let prefix = req.key("");
    store
        .list(&req.ctx.sandbox, &prefix)
        .into_iter()
        .map(|(k, v)| (k[prefix.len()..].to_string(), v))
        .collect()
}

/// One page of `items`: `maxResults`/`nextToken`, or `pageSize`/`marker` with `marker` set.
pub fn page(req: &Req, member: &str, items: Vec<Value>, marker: bool) -> R<Value> {
    let (size_name, token_name, next_name) = if marker {
        ("pageSize", "marker", "nextMarker")
    } else {
        ("maxResults", "nextToken", "nextToken")
    };
    let size = match req.number(size_name)? {
        None => 250,
        Some(n) if (1..=250).contains(&n) => n as usize,
        Some(_) => return Err(invalid(format!("{size_name} must be between 1 and 250"))),
    };
    let start = match req.arg(token_name) {
        None => 0,
        Some(t) => t
            .parse::<usize>()
            .map_err(|_| invalid(format!("invalid {token_name}")))?,
    };
    let end = start.saturating_add(size).min(items.len());
    let chunk = items.get(start.min(end)..end).unwrap_or_default().to_vec();
    let mut out = json!({ member: chunk });
    if end < items.len() {
        out[next_name] = json!(end.to_string());
    }
    Ok(out)
}

/// An object without the members that are null.
pub fn compact(v: Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(
            o.into_iter()
                .filter(|(_, v)| !v.is_null())
                .collect::<Map<_, _>>(),
        ),
        other => other,
    }
}

pub fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}
