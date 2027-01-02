//! Resource collections of the AIP standard methods, for facades whose resources need checks
//! of their own. Every write happens under one lock, so a check and the write it allows cannot
//! be separated by another request.

use crate::{lists, query, ts};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, Host, OpInput, OpOutput, RequestContext, SandboxId, Store};
use serde_json::{json, Map, Value};
use std::sync::{Mutex, MutexGuard};

/// One collection, such as `certificates`.
pub struct Kind {
    pub collection: &'static str,
    /// The query parameter that names a new resource; empty when the body names it.
    pub id_query: &'static str,
    /// The message name, when writes answer with a long-running operation.
    pub lro: Option<&'static str>,
    /// Members only the server sets.
    pub output_only: &'static [&'static str],
    /// Members a patch cannot change.
    pub immutable: &'static [&'static str],
    /// Whether the resource carries `createTime` and `updateTime`.
    pub timestamps: bool,
}

/// What a facade checks or adds around the standard methods. Each runs under the store's lock.
pub trait Rules {
    /// Checks a resource about to be stored and fills in what the server sets.
    fn create(
        &self,
        _ctx: &RequestContext,
        _kind: &Kind,
        _name: &str,
        _body: &mut Value,
    ) -> Result<(), CloudError> {
        Ok(())
    }

    fn update(
        &self,
        _ctx: &RequestContext,
        _kind: &Kind,
        _name: &str,
        _old: &Value,
        _new: &mut Value,
    ) -> Result<(), CloudError> {
        Ok(())
    }

    /// Refuses or cleans up after a delete.
    fn delete(
        &self,
        _ctx: &RequestContext,
        _kind: &Kind,
        _name: &str,
        _input: &OpInput,
    ) -> Result<(), CloudError> {
        Ok(())
    }

    /// The part of a parent name that is a stored resource, where the rest always exists.
    fn stored_parent<'a>(&self, parent: &'a str) -> &'a str {
        parent
    }

    /// Adds what is computed each time the resource is read.
    fn view(&self, _ctx: &RequestContext, _kind: &Kind, _body: &mut Value) {}
}

pub struct Records {
    store: Store<Value>,
    operations: Store<Value>,
    lock: Mutex<()>,
    host: Host,
    /// `google.cloud.<api>.v1`, for the types named in operations.
    package: &'static str,
}

pub fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, message).with_code("INVALID_ARGUMENT")
}

pub fn precondition(message: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, message).with_code("FAILED_PRECONDITION")
}

pub fn not_found(name: &str) -> CloudError {
    CloudError::new(
        ErrorKind::NotFound,
        format!("Resource '{name}' was not found"),
    )
    .with_code("NOT_FOUND")
}

pub fn exists(name: &str) -> CloudError {
    CloudError::new(
        ErrorKind::AlreadyExists,
        format!("Resource '{name}' already exists"),
    )
    .with_code("ALREADY_EXISTS")
}

/// 1 to 63 lowercase letters, digits and hyphens, starting with a letter.
pub fn check_id(id: &str) -> Result<(), CloudError> {
    let ok = (1..=63).contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && !id.ends_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    ok.then_some(())
        .ok_or_else(|| invalid(format!("Invalid resource id '{id}'.")))
}

/// The resource name of an operation such as `projects.locations.a.b.get`: the path parameters
/// of each collection it names, stopping before the collection for `create` and `list`.
pub fn name_of(op: &str, input: &OpInput) -> String {
    let mut segments: Vec<&str> = op.split('.').collect();
    let verb = segments.pop().unwrap_or_default();
    if matches!(verb, "create" | "list") {
        segments.pop();
    }
    segments
        .iter()
        .map(|c| {
            let id = input.param(&format!("{c}Id")).unwrap_or_default();
            format!("{c}/{id}")
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Refuses a write that names an `etag` the resource no longer has.
pub fn check_etag(current: &Value, sent: Option<&str>) -> Result<(), CloudError> {
    match sent {
        Some(sent) if !sent.is_empty() && current["etag"] != sent => Err(CloudError::conflict(
            "The etag does not match the current one.",
        )
        .with_code("ABORTED")),
        _ => Ok(()),
    }
}

/// `snake_case` as `camelCase`: update masks arrive in either.
fn camel(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut upper = false;
    for c in name.chars() {
        match c {
            '_' => upper = true,
            c if upper => {
                out.push(c.to_ascii_uppercase());
                upper = false;
            }
            c => out.push(c),
        }
    }
    out
}

fn set(target: &mut Map<String, Value>, path: &[String], value: Option<&Value>) {
    let Some((head, rest)) = path.split_first() else {
        return;
    };
    if rest.is_empty() {
        match value {
            Some(v) => target.insert(head.clone(), v.clone()),
            None => target.remove(head),
        };
        return;
    }
    let child = target.entry(head.clone()).or_insert_with(|| json!({}));
    if let Some(o) = child.as_object_mut() {
        set(o, rest, value);
    }
}

impl Records {
    /// `resources` and `operations` are the two state namespaces.
    pub fn new(
        host: &Host,
        resources: &'static str,
        operations: &'static str,
        package: &'static str,
    ) -> Self {
        Records {
            store: Store::new(host.state.clone(), resources),
            operations: Store::new(host.state.clone(), operations),
            lock: Mutex::new(()),
            host: host.clone(),
            package,
        }
    }

    pub fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn get(&self, sb: &SandboxId, name: &str) -> Option<Value> {
        self.store.get(sb, name)
    }

    pub fn require(&self, sb: &SandboxId, name: &str) -> Result<Value, CloudError> {
        self.get(sb, name).ok_or_else(|| not_found(name))
    }

    pub fn put(&self, sb: &SandboxId, name: &str, body: &Value) -> Result<(), CloudError> {
        self.store.put(sb, name, body)
    }

    pub fn remove(&self, sb: &SandboxId, name: &str) {
        self.store.delete(sb, name);
    }

    /// The resources directly in `collection` (`<parent>/<collection>`), in name order. A
    /// parent segment of `-` matches any.
    pub fn list(&self, sb: &SandboxId, collection: &str) -> Vec<(String, Value)> {
        let wanted: Vec<&str> = collection.split('/').collect();
        let fixed = collection.split("/-").next().unwrap_or(collection);
        let mut all: Vec<_> = self
            .store
            .list(sb, &format!("{fixed}/"))
            .into_iter()
            .filter(|(k, _)| {
                let got: Vec<&str> = k.split('/').collect();
                got.len() == wanted.len() + 1
                    && wanted.iter().zip(&got).all(|(w, g)| *w == "-" || w == g)
            })
            .collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all
    }

    /// Stores a finished operation under the resource's location and returns it.
    pub fn operation(
        &self,
        sb: &SandboxId,
        target: &str,
        verb: &str,
        response: Value,
    ) -> Result<Value, CloudError> {
        // Operations sit under the location, or under its collection where there are several.
        let depth = match target.split('/').nth(4) {
            Some("collections") => 6,
            _ => 4,
        };
        let location: Vec<&str> = target.split('/').take(depth).collect();
        let name = format!(
            "{}/operations/operation-{}",
            location.join("/"),
            self.host.ids.hex(16)
        );
        let now = ts(self.host.clock.now());
        let op = json!({
            "name": name,
            "done": true,
            "metadata": {
                "@type": format!("type.googleapis.com/{}.OperationMetadata", self.package),
                "createTime": now, "endTime": now, "target": target, "verb": verb,
                "apiVersion": "v1",
            },
            "response": response,
        });
        self.operations.put(sb, &name, &op)?;
        Ok(op)
    }

    /// Replaces a stored operation, for a response that was completed after the write.
    pub fn put_operation(&self, sb: &SandboxId, operation: &Value) -> Result<(), CloudError> {
        let name = operation["name"].as_str().unwrap_or_default();
        self.operations.put(sb, name, operation)
    }

    fn typed(&self, message: &str, mut body: Value) -> Value {
        if let Some(o) = body.as_object_mut() {
            o.insert(
                "@type".into(),
                json!(format!("type.googleapis.com/{}.{message}", self.package)),
            );
        }
        body
    }

    /// The `operations.*` methods over the operations stored by writes.
    pub fn operations_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let name = name_of(op, input);
        let found = || {
            self.operations
                .get(sb, &name)
                .ok_or_else(|| not_found(&name))
        };
        Ok(OpOutput::json(match op.rsplit('.').next() {
            Some("get") => found()?,
            Some("list") => {
                let prefix = format!("{name}/operations/").replacen("//", "/", 1);
                let items = self
                    .operations
                    .list(sb, &prefix)
                    .into_iter()
                    .map(|(_, v)| v)
                    .collect();
                lists::page(input, "operations", items)?
            }
            // Every operation is finished when it is returned, so there is nothing to cancel.
            Some("cancel") => {
                found()?;
                json!({})
            }
            Some("delete") => {
                found()?;
                self.operations.delete(sb, &name);
                json!({})
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, op)),
        }))
    }

    fn render(&self, ctx: &RequestContext, kind: &Kind, rules: &dyn Rules, mut v: Value) -> Value {
        rules.view(ctx, kind, &mut v);
        v
    }

    /// Serves `create`, `get`, `list`, `patch` and `delete` of `kind`.
    pub fn serve(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
        kind: &Kind,
        rules: &dyn Rules,
    ) -> Result<OpOutput, CloudError> {
        crate::refuse_dry_run(input)?;
        let sb = &ctx.sandbox;
        let verb = op.rsplit('.').next().unwrap_or_default();
        let name = name_of(op, input);
        let parent_exists = |name: &str| -> Result<(), CloudError> {
            // `projects/p/locations/l` is not a stored resource; anything below it is.
            let name = rules.stored_parent(name);
            match name.split('/').count() > 4 && !name.split('/').any(|s| s == "-") {
                true => self.require(sb, name).map(drop),
                false => Ok(()),
            }
        };
        match verb {
            "get" => {
                let body = self.require(sb, &name)?;
                Ok(OpOutput::json(self.render(ctx, kind, rules, body)))
            }
            "list" => {
                if query(input, "orderBy").is_some_and(|o| !o.is_empty()) {
                    return Err(invalid("MCLE does not support orderBy."));
                }
                parent_exists(&name)?;
                let collection = format!("{name}/{}", kind.collection);
                let items = self
                    .list(sb, &collection)
                    .into_iter()
                    .map(|(_, v)| self.render(ctx, kind, rules, v))
                    .collect();
                Ok(OpOutput::json(lists::page(input, kind.collection, items)?))
            }
            "create" => {
                let mut body = match &input.body {
                    Value::Object(o) => o.clone(),
                    Value::Null => Map::new(),
                    _ => return Err(invalid("The request body must be an object.")),
                };
                for field in kind.output_only {
                    body.remove(*field);
                }
                let id = if kind.id_query.is_empty() {
                    body.get("name")
                        .and_then(Value::as_str)
                        .and_then(|n| n.rsplit('/').next())
                        .unwrap_or_default()
                        .to_string()
                } else {
                    query(input, kind.id_query).unwrap_or_default().to_string()
                };
                if id.is_empty() {
                    return Err(invalid(format!("`{}` is required.", kind.id_query)));
                }
                let full = format!("{name}/{}/{id}", kind.collection);
                let _guard = self.lock();
                parent_exists(&name)?;
                if self.get(sb, &full).is_some() {
                    return Err(exists(&full));
                }
                body.insert("name".into(), json!(full));
                if kind.timestamps {
                    let now = ts(self.host.clock.now());
                    body.insert("createTime".into(), json!(now));
                    body.insert("updateTime".into(), json!(now));
                }
                let mut body = Value::Object(body);
                rules.create(ctx, kind, &full, &mut body)?;
                self.put(sb, &full, &body)?;
                self.written(ctx, kind, rules, &full, "create", body)
            }
            "patch" => {
                let sent = input
                    .body
                    .as_object()
                    .ok_or_else(|| invalid("The request body must be an object."))?;
                let mask: Vec<String> = query(input, "updateMask")
                    .filter(|m| !m.is_empty() && *m != "*")
                    .map(|m| m.split(',').map(str::to_string).collect())
                    .unwrap_or_else(|| {
                        sent.keys()
                            .filter(|k| *k != "name" && !kind.output_only.contains(&k.as_str()))
                            .cloned()
                            .collect()
                    });
                let _guard = self.lock();
                let old = self.require(sb, &name)?;
                check_etag(&old, sent.get("etag").and_then(Value::as_str))?;
                let mut new = old.as_object().cloned().unwrap_or_default();
                for path in &mask {
                    let path: Vec<String> = path.trim().split('.').map(camel).collect();
                    let value = path
                        .iter()
                        .try_fold(&input.body, |v, k| v.get(k))
                        .filter(|v| !v.is_null());
                    let top = path[0].as_str();
                    if kind.output_only.contains(&top) || top == "name" {
                        return Err(invalid(format!("Field '{top}' is output only.")));
                    }
                    if kind.immutable.contains(&top)
                        && path.iter().try_fold(&old, |v, k| v.get(k)) != value
                    {
                        return Err(invalid(format!("Field '{top}' cannot be changed.")));
                    }
                    set(&mut new, &path, value);
                }
                if kind.timestamps {
                    new.insert("updateTime".into(), json!(ts(self.host.clock.now())));
                }
                let mut new = Value::Object(new);
                rules.update(ctx, kind, &name, &old, &mut new)?;
                self.put(sb, &name, &new)?;
                self.written(ctx, kind, rules, &name, "update", new)
            }
            "delete" => {
                let _guard = self.lock();
                self.require(sb, &name)?;
                rules.delete(ctx, kind, &name, input)?;
                self.remove(sb, &name);
                Ok(OpOutput::json(match kind.lro {
                    Some(_) => self.operation(
                        sb,
                        &name,
                        "delete",
                        json!({"@type": "type.googleapis.com/google.protobuf.Empty"}),
                    )?,
                    None => json!({}),
                }))
            }
            _ => Err(CloudError::not_implemented(&ctx.service, op)),
        }
    }

    fn written(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        rules: &dyn Rules,
        name: &str,
        verb: &str,
        body: Value,
    ) -> Result<OpOutput, CloudError> {
        let view = self.render(ctx, kind, rules, body);
        Ok(OpOutput::json(match kind.lro {
            Some(message) => self.operation(&ctx.sandbox, name, verb, self.typed(message, view))?,
            None => view,
        }))
    }
}
