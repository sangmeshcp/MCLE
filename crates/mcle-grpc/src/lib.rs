#![forbid(unsafe_code)]

//! gRPC for the gateway (RFC 0008), with no knowledge of any cloud or service: an adapter
//! supplies the descriptors, and unary calls become the REST request its facades already serve.

mod api;
mod frame;
mod status;
mod transcode;

pub use api::{Api, Method};

/// A trailers-only error response for a request that no descriptor set covers.
pub fn status_response(status: &Status) -> (http::HeaderMap, GrpcBody) {
    api::bare_status(status)
}
pub use frame::{framed, parse_timeout, Encoding, GrpcBody, MessageReader, MAX_MESSAGE};
pub use status::{Code, Status};
pub use transcode::RestCall;
