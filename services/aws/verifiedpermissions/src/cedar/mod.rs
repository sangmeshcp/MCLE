//! A subset of the Cedar policy language: parsed and evaluated here, and anything outside it
//! refused when a policy is saved, so that a decision is never a guess.

mod eval;
mod parse;
#[cfg(test)]
mod tests;

pub(crate) use eval::{authorize, Entities, Entity, Request};
pub(crate) use parse::parse;

use std::collections::{BTreeMap, BTreeSet};

/// An entity's type, with its namespace, and id.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Uid {
    pub ty: String,
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Value {
    Bool(bool),
    Long(i64),
    String(String),
    Entity(Uid),
    Set(BTreeSet<Value>),
    Record(BTreeMap<String, Value>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    Permit,
    Forbid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Var {
    Principal,
    Action,
    Resource,
    Context,
}

/// What a scope names: an entity, or a template's slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Entity(Uid),
    Slot,
}

/// The constraint on `principal` or `resource`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    Any,
    Eq(Target),
    In(Target),
    Is(String, Option<Target>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ActionScope {
    Any,
    Eq(Uid),
    In(Vec<Uid>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BinOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Method {
    Contains,
    ContainsAll,
    ContainsAny,
    IsEmpty,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Expr {
    Lit(Value),
    Var(Var),
    If(Box<Expr>, Box<Expr>, Box<Expr>),
    Or(Vec<Expr>),
    And(Vec<Expr>),
    Not(Box<Expr>),
    Neg(Box<Expr>),
    Bin(BinOp, Box<Expr>, Box<Expr>),
    /// `first`, then each term added (`false`) or subtracted (`true`).
    Sum(Box<Expr>, Vec<(bool, Expr)>),
    Product(Vec<Expr>),
    Has(Box<Expr>, String),
    /// The pattern between wildcards.
    Like(Box<Expr>, Vec<String>),
    Is(Box<Expr>, String, Option<Box<Expr>>),
    Attr(Box<Expr>, String),
    Call(Box<Expr>, Method, Option<Box<Expr>>),
    Set(Vec<Expr>),
    Record(Vec<(String, Expr)>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Policy {
    pub effect: Effect,
    pub principal: Scope,
    pub action: ActionScope,
    pub resource: Scope,
    /// `(true for when, false for unless, the condition)`.
    pub conditions: Vec<(bool, Expr)>,
}

impl Policy {
    /// Whether the principal, and whether the resource, is a template slot.
    pub fn slots(&self) -> (bool, bool) {
        let slot = |s: &Scope| {
            matches!(
                s,
                Scope::Eq(Target::Slot)
                    | Scope::In(Target::Slot)
                    | Scope::Is(_, Some(Target::Slot))
            )
        };
        (slot(&self.principal), slot(&self.resource))
    }

    /// A template with its slots filled.
    pub fn link(mut self, principal: Option<&Uid>, resource: Option<&Uid>) -> Policy {
        let fill = |s: &mut Scope, with: Option<&Uid>| {
            if let (Scope::Eq(t) | Scope::In(t) | Scope::Is(_, Some(t)), Some(uid)) = (s, with) {
                if *t == Target::Slot {
                    *t = Target::Entity(uid.clone());
                }
            }
        };
        fill(&mut self.principal, principal);
        fill(&mut self.resource, resource);
        self
    }
}
