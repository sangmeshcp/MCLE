#![forbid(unsafe_code)]
//! A GraphQL (October 2021) server core without transport: schema documents, executable
//! documents, validation, execution through a [`Resolve`] implementation and introspection.
//! Subscriptions are parsed but not executed; directive definitions are accepted and only
//! `@skip`, `@include` and `@deprecated` change behaviour here.

mod ast;
mod execute;
mod introspect;
mod lex;
mod parse;
mod schema;
mod validate;

pub use ast::{Directive, Document, Operation, OperationKind, Selection, Type, Value};
pub use execute::{
    execute, select_operation, Failure, FieldError, FieldRequest, Resolve, Response,
};
pub use parse::{parse_document, parse_type_definition, parse_types, ParseError};
pub use schema::{Field, InputValue, Kind, Schema, TypeDef};

#[cfg(test)]
mod tests;
