#![forbid(unsafe_code)]

mod detect;
mod grpc;
mod inspect;
mod internal;
mod invoker;
mod permissions;
mod pipeline;
mod provision;
mod requests;
mod server;
pub mod tls;
mod upgrade;

/// Carries the key set with [`Gateway::set_owner_key`].
pub const OWNER_HEADER: &str = "x-mcle-owner";

pub use provision::{Provisioner, SnapshotHooks};
pub use server::{Gateway, GatewayConfig, Plugins, RunningGateway, TlsSettings};
