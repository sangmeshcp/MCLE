//! Template deployments over neutral resource graphs (RFC 0013): ordering, change sets,
//! rollback and resumption. It knows no template language and no cloud; providers reach
//! services only through the internal-call [`mcle_sdk::Invoker`].

#![forbid(unsafe_code)]

mod catalog;
mod engine;
mod graph;
mod model;
mod provider;

pub use catalog::{publish, published};
pub use engine::{NewStack, StackEngine, Update};
pub use model::*;
pub use provider::{Loader, ResourceProvider, StackCx, Template};
