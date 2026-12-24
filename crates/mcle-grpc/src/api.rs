//! A cloud's descriptor set, indexed by gRPC method.

use crate::frame::{status_headers, GrpcBody};
use crate::status::{Code, Status};
use crate::transcode::{RestCall, Rule};
use bytes::Bytes;
use http::HeaderMap;
use mcle_sdk::GrpcDescriptors;
use prost::Message as _;
use prost_reflect::{
    DescriptorPool, DeserializeOptions, DynamicMessage, MessageDescriptor, ReflectMessage as _,
    SerializeOptions, Value,
};
use std::collections::HashMap;

pub struct Method {
    input: MessageDescriptor,
    output: MessageDescriptor,
    client_streaming: bool,
    server_streaming: bool,
    /// The host clients address this service by (`google.api.default_host`).
    default_host: Option<String>,
    rules: Vec<Rule>,
}

pub struct Api {
    methods: HashMap<String, Method>,
    status: MessageDescriptor,
}

impl Api {
    pub fn load(descriptors: &GrpcDescriptors) -> Result<Api, String> {
        let pool = DescriptorPool::decode(descriptors.file_set).map_err(|e| e.to_string())?;
        let http = pool.get_extension_by_name("google.api.http");
        let host = pool.get_extension_by_name("google.api.default_host");
        let mut methods = HashMap::new();
        for service in pool.services() {
            let default_host = host.as_ref().and_then(|ext| {
                let options = service.options();
                if !options.has_extension(ext) {
                    return None;
                }
                options.get_extension(ext).as_str().map(str::to_string)
            });
            for m in service.methods() {
                let name = format!("{}/{}", service.full_name(), m.name());
                let mut rules = Vec::new();
                if let Some(o) = descriptors.http_overrides.iter().find(|o| o.method == name) {
                    rules.push(Rule::new(o.verb, o.path, o.body));
                } else if let Some(ext) = &http {
                    let options = m.options();
                    if options.has_extension(ext) {
                        if let Value::Message(rule) = options.get_extension(ext).as_ref() {
                            Rule::collect(rule, &mut rules);
                        }
                    }
                }
                methods.insert(
                    name,
                    Method {
                        input: m.input(),
                        output: m.output(),
                        client_streaming: m.is_client_streaming(),
                        server_streaming: m.is_server_streaming(),
                        default_host: default_host.clone(),
                        rules,
                    },
                );
            }
        }
        let status = pool
            .get_message_by_name("google.rpc.Status")
            .ok_or("google.rpc.Status is missing from the descriptor set")?;
        Ok(Api { methods, status })
    }

    /// `name` is the request path without its leading slash: `package.Service/Method`.
    pub fn method(&self, name: &str) -> Option<&Method> {
        self.methods.get(name)
    }

    pub fn methods(&self) -> impl Iterator<Item = (&str, &Method)> {
        self.methods.iter().map(|(n, m)| (n.as_str(), m))
    }

    fn details(&self, status: &Status) -> Option<Vec<u8>> {
        if status.details.is_empty() {
            return None;
        }
        let json = serde_json::json!({
            "code": status.code as u8,
            "message": status.message,
            "details": status.details,
        });
        // A detail type that is not compiled in drops the details, never the status.
        DynamicMessage::deserialize(self.status.clone(), json)
            .ok()
            .map(|m| m.encode_to_vec())
    }

    /// The details of a server's serialized `google.rpc.Status`, in their JSON `Any` form.
    /// Empty when a type is not compiled in.
    pub fn decode_details(&self, status: &[u8]) -> Vec<serde_json::Value> {
        DynamicMessage::decode(self.status.clone(), status)
            .ok()
            .filter(|m| within_depth(m, 0))
            .and_then(|m| {
                m.serialize_with_options(serde_json::value::Serializer, &SerializeOptions::new())
                    .ok()
            })
            .and_then(|mut v| match v["details"].take() {
                serde_json::Value::Array(a) => Some(a),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// The headers of a trailers-only response, or the trailers of a stream.
    pub fn status_headers(&self, status: &Status) -> HeaderMap {
        status_headers(status, self.details(status).as_deref())
    }
}

/// A trailers-only response for a request that no descriptor set covers.
pub(crate) fn bare_status(status: &Status) -> (HeaderMap, GrpcBody) {
    (status_headers(status, None), GrpcBody::empty())
}

/// prost's own limit, which it starts over for each `google.protobuf.Any` it unpacks.
const MAX_DEPTH: usize = 100;

/// Whether `message`, unpacking any `Any`, nests no deeper than `MAX_DEPTH`. Writing it as JSON
/// recurses once a level, and a stack overflow ends the process.
fn within_depth(message: &DynamicMessage, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    let descriptor = message.descriptor();
    if descriptor.full_name() == "google.protobuf.Any" {
        let url = message.get_field_by_name("type_url");
        let packed = message.get_field_by_name("value");
        let inner = url
            .as_deref()
            .and_then(Value::as_str)
            .and_then(|u| u.rsplit('/').next())
            .and_then(|name| descriptor.parent_pool().get_message_by_name(name))
            .zip(packed.as_deref().and_then(Value::as_bytes).cloned())
            .and_then(|(of, bytes)| DynamicMessage::decode(of, bytes).ok());
        // One that cannot be unpacked fails when it is written.
        return inner.is_none_or(|m| within_depth(&m, depth + 1));
    }
    let fits = |v: &Value| v.as_message().is_none_or(|m| within_depth(m, depth + 1));
    message.fields().all(|(_, v)| match v {
        Value::List(items) => items.iter().all(fits),
        Value::Map(entries) => entries.values().all(fits),
        v => fits(v),
    })
}

impl Method {
    /// The client sends a stream of messages, which no REST request can stand for.
    pub fn is_client_streaming(&self) -> bool {
        self.client_streaming
    }

    /// The server answers with a stream. Without client streaming, the REST form of such a
    /// method answers a JSON array of the messages.
    pub fn is_server_streaming(&self) -> bool {
        self.server_streaming
    }

    pub fn default_host(&self) -> Option<&str> {
        self.default_host.as_deref()
    }

    pub fn has_http_rule(&self) -> bool {
        !self.rules.is_empty()
    }

    /// Each binding's verb and a path fitting its template, for checks against route tables.
    pub fn sample_calls(&self) -> Vec<(&str, String)> {
        self.rules.iter().map(Rule::sample).collect()
    }

    /// The request message as proto3 JSON.
    pub fn decode(&self, message: Bytes) -> Result<serde_json::Value, Status> {
        let message = DynamicMessage::decode(self.input.clone(), message)
            .map_err(|e| Status::new(Code::Internal, format!("invalid request message: {e}")))?;
        if !within_depth(&message, 0) {
            return Err(Status::new(
                Code::Internal,
                "invalid request message: recursion limit reached",
            ));
        }
        message
            .serialize_with_options(serde_json::value::Serializer, &SerializeOptions::new())
            .map_err(|e| Status::new(Code::InvalidArgument, format!("invalid request: {e}")))
    }

    fn parse_output(
        &self,
        json: serde_json::Value,
        strict: bool,
    ) -> Result<DynamicMessage, serde_json::Error> {
        let json = match json {
            serde_json::Value::Null => serde_json::Value::Object(Default::default()),
            other => other,
        };
        DynamicMessage::deserialize_with_options(
            self.output.clone(),
            json,
            &DeserializeOptions::new().deny_unknown_fields(strict),
        )
    }

    /// The response message from proto3 JSON. Members the proto does not have are dropped.
    pub fn encode(&self, json: serde_json::Value) -> Result<Vec<u8>, Status> {
        self.parse_output(json, false)
            .map(|m| m.encode_to_vec())
            .map_err(|e| Status::new(Code::Internal, format!("cannot encode the response: {e}")))
    }

    /// Fails if encoding `json` as the response would drop any of it.
    pub fn check_response(&self, json: serde_json::Value) -> Result<(), String> {
        self.parse_output(json, true)
            .map(|_| ())
            .map_err(|e| format!("{}: {e}", self.output.full_name()))
    }

    /// A request message from proto3 JSON, for a call MCLE makes to another server. A member
    /// the proto does not have is an error.
    pub fn encode_request(&self, json: serde_json::Value) -> Result<Vec<u8>, Status> {
        DynamicMessage::deserialize_with_options(
            self.input.clone(),
            json,
            &DeserializeOptions::new().deny_unknown_fields(true),
        )
        .map(|m| m.encode_to_vec())
        .map_err(|e| Status::new(Code::InvalidArgument, format!("invalid request: {e}")))
    }

    /// A response message another server sent, as proto3 JSON.
    pub fn decode_response(&self, message: Bytes) -> Result<serde_json::Value, Status> {
        let bad =
            |e: String| Status::new(Code::Internal, format!("invalid response message: {e}"));
        let message = DynamicMessage::decode(self.output.clone(), message)
            .map_err(|e| bad(e.to_string()))?;
        if !within_depth(&message, 0) {
            return Err(bad("recursion limit reached".into()));
        }
        message
            .serialize_with_options(serde_json::value::Serializer, &SerializeOptions::new())
            .map_err(|e| bad(e.to_string()))
    }

    /// The REST request this unary call maps to, by its `google.api.http` rules.
    pub fn transcode(&self, message: Bytes) -> Result<RestCall, Status> {
        let json = self.decode(message)?;
        if self.rules.is_empty() {
            return Err(Status::new(
                Code::Unimplemented,
                "this method has no HTTP mapping",
            ));
        }
        self.rules
            .iter()
            .find_map(|r| r.apply(&self.input, &json))
            .ok_or_else(|| {
                Status::new(
                    Code::InvalidArgument,
                    format!(
                        "a resource name in {} is missing or malformed",
                        self.input.full_name()
                    ),
                )
            })
    }
}
