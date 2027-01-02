//! Resource types: a property schema each, and the service calls behind it. The schema is the
//! whole of what a template may say; anything else fails before a resource is created.

mod apigw;
pub mod custom;
mod dynamodb;
mod events;
mod iam;
mod lambda;
mod logs_ssm;
pub mod nested;
mod s3;
mod secrets_kms;
mod sfn;
mod sns;
mod sqs;

use mcle_engine_stack::{
    Impact, Physical, Progress, ResourceProvider, StackCx, StackEngine, StackError,
};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{Body, CallTarget, CloudError, OpOutput, Scope};
use serde_json::{json, Map, Value};
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
pub enum Kind {
    Str,
    Num,
    Bool,
    /// A policy document or other free-form JSON.
    Json,
    Enum(&'static [&'static str]),
    List(&'static Kind),
    Struct(&'static [Prop]),
}

#[derive(Clone, Copy, Debug)]
pub struct Prop {
    pub name: &'static str,
    pub kind: Kind,
    pub required: bool,
    /// Changing it replaces the resource.
    pub replace: bool,
}

pub const fn p(name: &'static str, kind: Kind) -> Prop {
    Prop {
        name,
        kind,
        required: false,
        replace: false,
    }
}

impl Prop {
    pub const fn req(mut self) -> Prop {
        self.required = true;
        self
    }
    pub const fn fixed(mut self) -> Prop {
        self.replace = true;
        self
    }
}

pub const TAG: &[Prop] = &[p("Key", Kind::Str).req(), p("Value", Kind::Str).req()];
pub const TAGS: Kind = Kind::List(&Kind::Struct(TAG));

#[async_trait::async_trait]
pub trait Handler: Send + Sync {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError>;
    async fn update(
        &self,
        api: &Api<'_>,
        current: &Physical,
        old: &Value,
        new: &Value,
    ) -> Result<Physical, StackError>;
    async fn delete(
        &self,
        api: &Api<'_>,
        current: &Physical,
        props: &Value,
    ) -> Result<(), StackError>;
}

pub struct TypeDef {
    pub name: &'static str,
    pub props: &'static [Prop],
    /// What `Fn::GetAtt` can read.
    pub attributes: &'static [&'static str],
    pub handler: &'static dyn Handler,
}

pub const TYPES: &[&TypeDef] = &[
    &s3::BUCKET,
    &s3::BUCKET_POLICY,
    &sqs::QUEUE,
    &sqs::QUEUE_POLICY,
    &sns::TOPIC,
    &sns::TOPIC_POLICY,
    &sns::SUBSCRIPTION,
    &dynamodb::TABLE,
    &iam::ROLE,
    &iam::POLICY,
    &iam::MANAGED_POLICY,
    &iam::INSTANCE_PROFILE,
    &lambda::FUNCTION,
    &lambda::PERMISSION,
    &lambda::LAYER_VERSION,
    &lambda::VERSION,
    &lambda::ALIAS,
    &lambda::EVENT_SOURCE_MAPPING,
    &logs_ssm::LOG_GROUP,
    &logs_ssm::PARAMETER,
    &secrets_kms::SECRET,
    &secrets_kms::KEY,
    &secrets_kms::KMS_ALIAS,
    &events::RULE,
    &events::REPOSITORY,
    &apigw::REST_API,
    &apigw::DEPLOYMENT,
    &apigw::STAGE,
    &apigw::HTTP_API,
    &apigw::HTTP_STAGE,
    &sfn::STATE_MACHINE,
];

pub fn lookup(name: &str) -> Option<&'static TypeDef> {
    TYPES.iter().find(|t| t.name == name).copied()
}

pub fn register(engine: &StackEngine) {
    for t in TYPES {
        engine.register(t.name, Arc::new(Provider(t)));
        // Cloud Control works on these types too.
        mcle_engine_stack::publish(t.name, Arc::new(Provider(t)));
    }
    engine.register("AWS::CDK::Metadata", Arc::new(Metadata));
    engine.register(custom::TYPE, Arc::new(custom::Custom));
    engine.register(custom::PREFIXED, Arc::new(custom::Custom));
    engine.register(nested::TYPE, Arc::new(nested::Nested));
}

/// The intrinsic `v` is, if it is one.
pub fn intrinsic(v: &Value) -> Option<(&str, &Value)> {
    let o = v.as_object()?;
    let (k, args) = o.iter().next()?;
    (o.len() == 1 && (k == "Ref" || k.starts_with("Fn::"))).then_some((k.as_str(), args))
}

fn invalid(path: &str, why: &str) -> StackError {
    StackError::new(format!("Property validation failure: {path} {why}"))
}

/// Checks `v` against the schema. Intrinsics stand for any value, except that both branches of
/// `Fn::If` are checked.
pub fn check(v: &Value, kind: Kind, path: &str) -> Result<(), StackError> {
    if let Some((name, args)) = intrinsic(v) {
        if name == "Fn::If" {
            for branch in args.as_array().into_iter().flatten().skip(1) {
                check(branch, kind, path)?;
            }
        }
        return Ok(());
    }
    // A dynamic reference is a string whatever it stands for.
    if v.as_str().is_some_and(|s| s.contains("{{resolve:")) {
        return Ok(());
    }
    let ok = match kind {
        Kind::Str => v.is_string() || v.is_number() || v.is_boolean(),
        Kind::Num => v.is_number() || v.as_str().is_some_and(|s| s.parse::<f64>().is_ok()),
        Kind::Bool => v.is_boolean() || matches!(v.as_str(), Some("true" | "false")),
        Kind::Json => v.is_object() || v.is_string() || v.is_array(),
        Kind::Enum(options) => {
            let found = v.as_str().is_some_and(|s| options.contains(&s));
            if !found {
                return Err(invalid(
                    path,
                    &format!("must be one of {}", options.join(", ")),
                ));
            }
            true
        }
        Kind::List(item) => {
            let Some(items) = v.as_array() else {
                return Err(invalid(path, "must be a list"));
            };
            for (i, x) in items.iter().enumerate() {
                check(x, *item, &format!("{path}[{i}]"))?;
            }
            true
        }
        Kind::Struct(props) => {
            let Some(o) = v.as_object() else {
                return Err(invalid(path, "must be an object"));
            };
            check_object(o, props, path)?;
            true
        }
    };
    ok.then_some(())
        .ok_or_else(|| invalid(path, "has the wrong type"))
}

fn check_object(o: &Map<String, Value>, props: &[Prop], path: &str) -> Result<(), StackError> {
    for (k, v) in o {
        let Some(prop) = props.iter().find(|x| x.name == k) else {
            return Err(StackError::new(format!(
                "Property validation failure: MCLE does not support the property {path}/{k}"
            )));
        };
        check(v, prop.kind, &format!("{path}/{k}"))?;
    }
    for prop in props {
        if prop.required && !o.contains_key(prop.name) {
            return Err(invalid(&format!("{path}/{}", prop.name), "is required"));
        }
    }
    Ok(())
}

pub fn check_properties(def: &TypeDef, properties: &Value) -> Result<(), StackError> {
    match properties {
        Value::Null => check_object(&Map::new(), def.props, ""),
        Value::Object(o) if intrinsic(properties).is_none() => check_object(o, def.props, ""),
        _ => Err(invalid("Properties", "must be an object")),
    }
}

struct Provider(&'static TypeDef);

#[async_trait::async_trait]
impl ResourceProvider for Provider {
    fn validate(&self, properties: &Value) -> Result<(), StackError> {
        check_properties(self.0, properties)
    }

    fn impact(&self, old: &Value, new: &Value) -> Impact {
        if old == new {
            Impact::NoChange
        } else if self
            .0
            .props
            .iter()
            .any(|x| x.replace && old[x.name] != new[x.name])
        {
            Impact::Replace
        } else {
            Impact::InPlace
        }
    }

    async fn create(&self, cx: &StackCx, props: Value) -> Result<Progress, StackError> {
        let api = Api(cx);
        self.0
            .handler
            .create(&api, &props)
            .await
            .map(Progress::Done)
    }

    async fn update(
        &self,
        cx: &StackCx,
        current: &Physical,
        old: Value,
        props: Value,
    ) -> Result<Progress, StackError> {
        let api = Api(cx);
        self.0
            .handler
            .update(&api, current, &old, &props)
            .await
            .map(Progress::Done)
    }

    async fn delete(
        &self,
        cx: &StackCx,
        current: &Physical,
        props: Value,
    ) -> Result<Progress, StackError> {
        let api = Api(cx);
        self.0.handler.delete(&api, current, &props).await?;
        Ok(Progress::Done(current.clone()))
    }
}

/// `AWS::CDK::Metadata` records how a template was made and has nothing behind it.
struct Metadata;

#[async_trait::async_trait]
impl ResourceProvider for Metadata {
    fn validate(&self, _: &Value) -> Result<(), StackError> {
        Ok(())
    }
    fn impact(&self, old: &Value, new: &Value) -> Impact {
        if old == new {
            Impact::NoChange
        } else {
            Impact::InPlace
        }
    }
    async fn create(&self, cx: &StackCx, _: Value) -> Result<Progress, StackError> {
        Ok(Progress::Done(Physical {
            id: cx.suffix(12),
            ..Default::default()
        }))
    }
    async fn update(
        &self,
        _: &StackCx,
        current: &Physical,
        _: Value,
        _: Value,
    ) -> Result<Progress, StackError> {
        Ok(Progress::Done(current.clone()))
    }
    async fn delete(
        &self,
        _: &StackCx,
        current: &Physical,
        _: Value,
    ) -> Result<Progress, StackError> {
        Ok(Progress::Done(current.clone()))
    }
}

/// A CFN scalar as the string services take.
pub fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// A CFN number, which templates may write as a string.
pub fn number(v: &Value) -> Value {
    match v {
        Value::String(s) => s.parse::<i64>().map_or_else(|_| v.clone(), Value::from),
        other => other.clone(),
    }
}

pub fn boolean(v: &Value) -> bool {
    v.as_bool().unwrap_or_else(|| v.as_str() == Some("true"))
}

pub fn list(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

/// The resource's own tags over the stack's.
pub fn tags(api: &Api<'_>, own: &Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for t in list(&api.0.extra["Tags"]).chain(list(own)) {
        let (k, v) = (text(&t["Key"]), text(&t["Value"]));
        out.retain(|(x, _)| *x != k);
        out.push((k, v));
    }
    out
}

pub fn tag_list(tags: &[(String, String)]) -> Value {
    Value::Array(
        tags.iter()
            .map(|(k, v)| json!({"Key": k, "Value": v}))
            .collect(),
    )
}

/// Removing a tag needs an operation MCLE does not have for this service.
pub fn kept(
    op: &str,
    before: &[(String, String)],
    after: &[(String, String)],
) -> Result<(), StackError> {
    match before
        .iter()
        .find(|(k, _)| after.iter().all(|(x, _)| x != k))
    {
        Some((k, _)) => Err(StackError::new(format!(
            "MCLE cannot remove the tag {k}: {op} is not implemented"
        ))),
        None => Ok(()),
    }
}

/// Internal calls in the shapes each service's clients send.
pub struct Api<'a>(pub &'a StackCx);

impl Api<'_> {
    pub fn account(&self) -> &str {
        match &self.0.scope {
            Scope::Aws { account, .. } => account,
            _ => "",
        }
    }

    pub fn region(&self) -> &str {
        match &self.0.scope {
            Scope::Aws { region, .. } => region,
            _ => "",
        }
    }

    /// `{stack}-{resource}-{suffix}` within `max` characters.
    pub fn name(&self, max: usize) -> String {
        let suffix = self.0.suffix(12);
        let mut head = format!("{}-{}", self.0.stack_name, self.0.logical_id);
        head.truncate(max.saturating_sub(suffix.len() + 1));
        format!("{head}-{suffix}")
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn raw(
        &self,
        service: &str,
        op: &str,
        params: Vec<(String, String)>,
        query: Vec<(String, String)>,
        headers: Vec<(String, String)>,
        body: Value,
        raw: Vec<u8>,
    ) -> Result<OpOutput, CloudError> {
        let target = CallTarget::Op {
            service: service.into(),
            op: op.into(),
            path_params: params,
        };
        self.0
            .invoke(target, query, headers, body, raw.into())
            .await
    }

    async fn send(
        &self,
        service: &str,
        op: &str,
        params: Vec<(String, String)>,
        body: Value,
        raw: Vec<u8>,
    ) -> Result<Value, CloudError> {
        let out = self
            .raw(service, op, params, Vec::new(), Vec::new(), body, raw)
            .await?;
        Ok(parsed(op, out.body))
    }

    /// A JSON or query-protocol operation.
    pub async fn call(&self, service: &str, op: &str, body: Value) -> Result<Value, CloudError> {
        self.send(service, op, Vec::new(), body, Vec::new()).await
    }

    /// A REST operation with path parameters.
    pub async fn rest(
        &self,
        service: &str,
        op: &str,
        params: &[(&str, &str)],
        body: Value,
    ) -> Result<Value, CloudError> {
        let params = params
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        self.send(service, op, params, body, Vec::new()).await
    }

    /// An S3 bucket operation whose payload is XML, as the SDKs send it.
    pub async fn s3_xml(
        &self,
        op: &str,
        bucket: &str,
        root: &str,
        content: &Value,
    ) -> Result<Value, CloudError> {
        let mut xml = String::new();
        element(root, content, &mut xml);
        let body = mcle_cloud_aws::xml::parse(xml.as_bytes()).unwrap_or(Value::Null);
        let params = vec![("Bucket".to_string(), bucket.to_string())];
        self.send("s3", op, params, body, xml.into_bytes()).await
    }

    pub async fn s3(&self, op: &str, bucket: &str, raw: Vec<u8>) -> Result<Value, CloudError> {
        let params = vec![("Bucket".to_string(), bucket.to_string())];
        self.send("s3", op, params, Value::Null, raw).await
    }
}

/// S3 XML has no list wrappers: every item of a list repeats its element.
fn element(name: &str, v: &Value, out: &mut String) {
    if let Value::Array(items) = v {
        items.iter().for_each(|x| element(name, x, out));
        return;
    }
    out.push('<');
    out.push_str(name);
    out.push('>');
    match v {
        Value::Object(o) => o.iter().for_each(|(k, x)| element(k, x, out)),
        scalar => {
            for c in text(scalar).chars() {
                match c {
                    '&' => out.push_str("&amp;"),
                    '<' => out.push_str("&lt;"),
                    '>' => out.push_str("&gt;"),
                    c => out.push(c),
                }
            }
        }
    }
    out.push_str("</");
    out.push_str(name);
    out.push('>');
}

/// A response body as JSON, whatever the service's protocol.
pub fn parsed(op: &str, body: Body) -> Value {
    match body {
        Body::Json(v) => v,
        Body::Text { data, .. } => match serde_json::from_str(&data) {
            Ok(v) => v,
            Err(_) => {
                let xml = mcle_cloud_aws::xml::parse(data.as_bytes()).unwrap_or(Value::Null);
                match xml.get(format!("{op}Response")) {
                    Some(r) => r.get(format!("{op}Result")).cloned().unwrap_or(Value::Null),
                    None => xml,
                }
            }
        },
        Body::Bytes { data, .. } => serde_json::from_slice(&data).unwrap_or(Value::Null),
        Body::Empty => Value::Null,
    }
}

/// The stack error a failed call shows in the resource's events.
pub fn failed(service: &str, e: CloudError) -> StackError {
    let code = match e.code.as_str() {
        "" => mcle_cloud_aws::default_code(e.kind).to_string(),
        c => c.to_string(),
    };
    StackError::new(format!(
        "{} (Service: {service}; Status Code: {}; Error Code: {code})",
        e.message, e.http_status
    ))
    .with_code(code)
}

/// Success when what was to be removed is already gone.
pub fn gone(service: &str, r: Result<Value, CloudError>) -> Result<(), StackError> {
    match r {
        Ok(_) => Ok(()),
        Err(e) if e.kind == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(failed(service, e)),
    }
}

/// Whether a lookup found something; errors other than "not found" fail the resource.
pub fn exists(service: &str, r: Result<Value, CloudError>) -> Result<Option<Value>, StackError> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(failed(service, e)),
    }
}

/// A create must not take over a resource the stack did not make.
pub fn claim(api: &Api<'_>, found: bool, type_name: &str, id: &str) -> Result<(), StackError> {
    if found && !api.0.resumed {
        return Err(StackError::new(format!(
            "Resource of type '{type_name}' with identifier '{id}' already exists."
        ))
        .with_code("AlreadyExistsException"));
    }
    Ok(())
}
