//! Cedar's evaluation and authorization semantics.

use super::{ActionScope, BinOp, Effect, Expr, Method, Policy, Scope, Target, Uid, Value, Var};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default)]
pub(crate) struct Entity {
    pub attributes: BTreeMap<String, Value>,
    pub parents: BTreeSet<Uid>,
}

pub(crate) type Entities = BTreeMap<Uid, Entity>;

pub(crate) struct Request {
    pub principal: Uid,
    pub action: Uid,
    pub resource: Uid,
    pub context: Value,
}

/// `(the policies that decided, whether it is allowed, errors by policy)`. A policy whose
/// evaluation errors takes no part; one `forbid` that applies outweighs every `permit`.
pub(crate) fn authorize(
    policies: &[(String, Policy)],
    request: &Request,
    entities: &Entities,
) -> (Vec<String>, bool, Vec<String>) {
    let world = World { request, entities };
    let (mut permits, mut forbids, mut errors) = (Vec::new(), Vec::new(), Vec::new());
    for (id, policy) in policies {
        match world.applies(policy) {
            Ok(true) if policy.effect == Effect::Permit => permits.push(id.clone()),
            Ok(true) => forbids.push(id.clone()),
            Ok(false) => {}
            Err(e) => errors.push(format!("error while evaluating policy {id}: {e}")),
        }
    }
    match forbids.is_empty() {
        true => {
            let allowed = !permits.is_empty();
            (permits, allowed, errors)
        }
        false => (forbids, false, errors),
    }
}

struct World<'a> {
    request: &'a Request,
    entities: &'a Entities,
}

type Eval = Result<Value, String>;

fn boolean(v: Value) -> Result<bool, String> {
    match v {
        Value::Bool(b) => Ok(b),
        _ => Err("type error: expected a boolean".into()),
    }
}

fn long(v: Value) -> Result<i64, String> {
    match v {
        Value::Long(n) => Ok(n),
        _ => Err("type error: expected a long".into()),
    }
}

fn set(v: Value) -> Result<BTreeSet<Value>, String> {
    match v {
        Value::Set(s) => Ok(s),
        _ => Err("type error: expected a set".into()),
    }
}

fn entity(v: Value) -> Result<Uid, String> {
    match v {
        Value::Entity(u) => Ok(u),
        _ => Err("type error: expected an entity".into()),
    }
}

fn overflow() -> String {
    "arithmetic overflow".into()
}

/// Whether `value` matches the pieces of a `like` pattern, which wildcards separate.
fn like(value: &str, parts: &[String]) -> bool {
    let (Some(first), Some(last)) = (parts.first(), parts.last()) else {
        return false;
    };
    if parts.len() == 1 {
        return value == first;
    }
    let Some(mut rest) = value.strip_prefix(first.as_str()) else {
        return false;
    };
    for part in &parts[1..parts.len() - 1] {
        match rest.find(part.as_str()) {
            Some(i) => rest = &rest[i + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(last.as_str())
}

impl World<'_> {
    /// Whether `child` is `ancestor` or descends from it.
    fn within(&self, child: &Uid, ancestor: &Uid) -> bool {
        let mut seen = BTreeSet::new();
        let mut next = vec![child];
        while let Some(uid) = next.pop() {
            if uid == ancestor {
                return true;
            }
            if seen.insert(uid) {
                if let Some(e) = self.entities.get(uid) {
                    next.extend(&e.parents);
                }
            }
        }
        false
    }

    fn scope(&self, scope: &Scope, uid: &Uid) -> Result<bool, String> {
        let named = |t: &Target| match t {
            Target::Entity(e) => Ok(e.clone()),
            Target::Slot => Err("the template slot has no value".to_string()),
        };
        Ok(match scope {
            Scope::Any => true,
            Scope::Eq(t) => *uid == named(t)?,
            Scope::In(t) => self.within(uid, &named(t)?),
            Scope::Is(ty, within) => {
                uid.ty == *ty
                    && match within {
                        Some(t) => self.within(uid, &named(t)?),
                        None => true,
                    }
            }
        })
    }

    fn applies(&self, p: &Policy) -> Result<bool, String> {
        let action = match &p.action {
            ActionScope::Any => true,
            ActionScope::Eq(a) => *a == self.request.action,
            ActionScope::In(all) => all.iter().any(|a| self.within(&self.request.action, a)),
        };
        if !action
            || !self.scope(&p.principal, &self.request.principal)?
            || !self.scope(&p.resource, &self.request.resource)?
        {
            return Ok(false);
        }
        for (when, condition) in &p.conditions {
            if boolean(self.eval(condition)?)? != *when {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn is_in(&self, left: Value, right: Value) -> Result<bool, String> {
        let child = entity(left)?;
        match right {
            Value::Entity(a) => Ok(self.within(&child, &a)),
            Value::Set(all) => {
                let all = all.into_iter().map(entity).collect::<Result<Vec<_>, _>>()?;
                Ok(all.iter().any(|a| self.within(&child, a)))
            }
            _ => Err("type error: `in` needs an entity or a set of entities".into()),
        }
    }

    /// The attributes of a record or an entity.
    fn attributes(&self, v: &Value) -> Result<Option<&BTreeMap<String, Value>>, String> {
        match v {
            Value::Entity(u) => Ok(self.entities.get(u).map(|e| &e.attributes)),
            _ => Err("type error: expected a record or an entity".into()),
        }
    }

    fn eval(&self, e: &Expr) -> Eval {
        Ok(match e {
            Expr::Lit(v) => v.clone(),
            Expr::Var(Var::Principal) => Value::Entity(self.request.principal.clone()),
            Expr::Var(Var::Action) => Value::Entity(self.request.action.clone()),
            Expr::Var(Var::Resource) => Value::Entity(self.request.resource.clone()),
            Expr::Var(Var::Context) => self.request.context.clone(),
            Expr::If(test, yes, no) => match boolean(self.eval(test)?)? {
                true => self.eval(yes)?,
                false => self.eval(no)?,
            },
            Expr::Or(all) => {
                for x in all {
                    if boolean(self.eval(x)?)? {
                        return Ok(Value::Bool(true));
                    }
                }
                Value::Bool(false)
            }
            Expr::And(all) => {
                for x in all {
                    if !boolean(self.eval(x)?)? {
                        return Ok(Value::Bool(false));
                    }
                }
                Value::Bool(true)
            }
            Expr::Not(x) => Value::Bool(!boolean(self.eval(x)?)?),
            Expr::Neg(x) => Value::Long(long(self.eval(x)?)?.checked_neg().ok_or_else(overflow)?),
            Expr::Bin(op, a, b) => {
                let (a, b) = (self.eval(a)?, self.eval(b)?);
                Value::Bool(match op {
                    BinOp::Eq => a == b,
                    BinOp::Ne => a != b,
                    BinOp::Lt => long(a)? < long(b)?,
                    BinOp::Le => long(a)? <= long(b)?,
                    BinOp::Gt => long(a)? > long(b)?,
                    BinOp::Ge => long(a)? >= long(b)?,
                    BinOp::In => self.is_in(a, b)?,
                })
            }
            Expr::Sum(first, rest) => {
                let mut total = long(self.eval(first)?)?;
                for (minus, x) in rest {
                    let n = long(self.eval(x)?)?;
                    total = match minus {
                        true => total.checked_sub(n),
                        false => total.checked_add(n),
                    }
                    .ok_or_else(overflow)?;
                }
                Value::Long(total)
            }
            Expr::Product(all) => {
                let mut total = 1i64;
                for x in all {
                    total = total
                        .checked_mul(long(self.eval(x)?)?)
                        .ok_or_else(overflow)?;
                }
                Value::Long(total)
            }
            Expr::Has(x, name) => {
                let target = self.eval(x)?;
                Value::Bool(match &target {
                    Value::Record(r) => r.contains_key(name),
                    other => self
                        .attributes(other)?
                        .is_some_and(|a| a.contains_key(name)),
                })
            }
            Expr::Like(x, parts) => match self.eval(x)? {
                Value::String(s) => Value::Bool(like(&s, parts)),
                _ => return Err("type error: `like` needs a string".into()),
            },
            Expr::Is(x, ty, within) => {
                let uid = entity(self.eval(x)?)?;
                let mut result = uid.ty == *ty;
                if result {
                    if let Some(w) = within {
                        result = self.is_in(Value::Entity(uid), self.eval(w)?)?;
                    }
                }
                Value::Bool(result)
            }
            Expr::Attr(x, name) => {
                let target = self.eval(x)?;
                let found = match &target {
                    Value::Record(r) => r.get(name),
                    other => match self.attributes(other)? {
                        Some(all) => all.get(name),
                        None => return Err("the entity does not exist".into()),
                    },
                };
                found
                    .cloned()
                    .ok_or_else(|| format!("the attribute `{name}` does not exist"))?
            }
            Expr::Call(x, method, argument) => {
                let target = set(self.eval(x)?)?;
                let argument = argument.as_ref().map(|a| self.eval(a)).transpose()?;
                Value::Bool(match (method, argument) {
                    (Method::IsEmpty, _) => target.is_empty(),
                    (Method::Contains, Some(v)) => target.contains(&v),
                    (Method::ContainsAll, Some(v)) => set(v)?.is_subset(&target),
                    (Method::ContainsAny, Some(v)) => !set(v)?.is_disjoint(&target),
                    (_, None) => return Err("the method needs an argument".into()),
                })
            }
            Expr::Set(all) => {
                Value::Set(all.iter().map(|x| self.eval(x)).collect::<Result<_, _>>()?)
            }
            Expr::Record(all) => Value::Record(
                all.iter()
                    .map(|(k, x)| Ok((k.clone(), self.eval(x)?)))
                    .collect::<Result<_, String>>()?,
            ),
        })
    }
}
