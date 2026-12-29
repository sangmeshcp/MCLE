//! Google Workflows' definition language, shared by the `workflows` service (which validates
//! sources) and the `workflowexecutions` service (which runs them on the workflow engine).

mod compile;
mod dialect;
pub mod expr;
pub mod yaml;

pub use compile::{compile, CONNECTORS, HTTP_CALLS};
pub use dialect::{http_error, Dialect};
