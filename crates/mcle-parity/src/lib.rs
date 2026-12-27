//! Recordings of real clouds (RFC 0019): what may be written, and how an emulator is checked
//! against it.

#![forbid(unsafe_code)]

pub mod check;
pub mod codec;
pub mod fixture;
pub mod message;
pub mod model;
pub mod redact;
pub mod scan;

#[path = "../gen/mod.rs"]
mod generated;
