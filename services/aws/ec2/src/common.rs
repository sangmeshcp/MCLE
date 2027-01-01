//! Tags, paging, filtered describes and address arithmetic shared by the custom operations.

use crate::{filters, invalid, matches, strings, Ec2};
use mcle_sdk::{error::ErrorKind, CloudError, CrudRecord, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};
use std::net::{Ipv4Addr, Ipv6Addr};

pub(crate) fn truthy(v: &Value) -> bool {
    v.as_bool()
        .unwrap_or_else(|| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("true")))
}

pub(crate) fn number(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str()?.parse().ok())
}

pub(crate) fn text(b: &Value, key: &str) -> String {
    b[key].as_str().unwrap_or_default().to_string()
}

pub(crate) fn opt<'a>(b: &'a Value, key: &str) -> Option<&'a str> {
    b[key].as_str().filter(|s| !s.is_empty())
}

pub(crate) fn list(v: &Value) -> Vec<Value> {
    crate::network::items(v)
}

pub(crate) fn dry_run(input: &OpInput) -> Result<(), CloudError> {
    if !truthy(&input.body["DryRun"]) {
        return Ok(());
    }
    Err(CloudError::new(
        ErrorKind::InvalidArgument,
        "Request would have succeeded, but DryRun flag is set.",
    )
    .with_code("DryRunOperation")
    .with_status(412))
}

pub(crate) fn missing(name: &str) -> CloudError {
    invalid(
        "MissingParameter",
        &format!("The request must contain the parameter {name}"),
    )
}

pub(crate) fn bad(message: &str) -> CloudError {
    invalid("InvalidParameterValue", message)
}

pub(crate) fn unsupported(message: &str) -> CloudError {
    invalid("Unsupported", message)
}

/// Fails when the request gives a member whose behaviour is not modelled.
pub(crate) fn refuse(b: &Value, keys: &[&str]) -> Result<(), CloudError> {
    match keys.iter().find(|k| !b[**k].is_null()) {
        Some(k) => Err(unsupported(&format!("MCLE does not support {k}"))),
        None => Ok(()),
    }
}

/// The tags `TagSpecification` (or `TagSpecifications`) gives resources of one type.
pub(crate) fn tags(input: &OpInput, kind: &str) -> Value {
    ["TagSpecification", "TagSpecifications"]
        .iter()
        .flat_map(|k| list(&input.body[*k]))
        .find(|s| s["ResourceType"] == kind)
        .map(|s| Value::Array(list(&s["Tag"])))
        .unwrap_or(json!([]))
}

/// A record body without the members only the emulator reads.
pub(crate) fn shown(mut body: Value) -> Value {
    if let Some(o) = body.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    body
}

/// One page of `items` and the response with it under `member`.
pub(crate) fn page(input: &OpInput, member: &str, items: Vec<Value>) -> Result<Value, CloudError> {
    let b = &input.body;
    let start = match opt(b, "NextToken") {
        Some(t) => t
            .parse::<usize>()
            .ok()
            .filter(|s| *s <= items.len())
            .ok_or_else(|| invalid("InvalidNextToken", "The NextToken is not valid"))?,
        None => 0,
    };
    let size = match b.get("MaxResults") {
        Some(v) => number(v)
            .filter(|n| (1..=1000).contains(n))
            .ok_or_else(|| bad("MaxResults must be between 1 and 1000"))?
            as usize,
        None => items.len(),
    };
    let end = items.len().min(start + size);
    let mut out = json!({ member: items[start..end] });
    if end < items.len() {
        out["NextToken"] = json!(end.to_string());
    }
    Ok(out)
}

impl Ec2 {
    pub(crate) fn region(ctx: &RequestContext) -> String {
        Self::parent(ctx)
            .1
            .rsplit('/')
            .next()
            .unwrap_or("us-east-1")
            .to_string()
    }

    pub(crate) fn all(&self, ctx: &RequestContext, ty: &str) -> Vec<CrudRecord> {
        self.generic
            .engine()
            .list(&ctx.sandbox, ty, &Self::parent(ctx).1)
    }

    pub(crate) fn remove(&self, ctx: &RequestContext, rec: &CrudRecord, ty: &str) {
        self.generic.engine().delete(&ctx.sandbox, ty, &rec.id);
    }

    /// A record that has not been deleted; deleted ones stay described for a while.
    pub(crate) fn current(
        &self,
        ctx: &RequestContext,
        ty: &str,
        id: &str,
    ) -> Result<CrudRecord, CloudError> {
        let rec = self.need(ctx, ty, id)?;
        if rec.body["State"] == "deleted" {
            let code = crate::resource(ty)
                .and_then(|r| r.hint("not_found_code"))
                .unwrap_or("NotFound");
            return Err(invalid(code, &format!("{id} does not exist")));
        }
        Ok(rec)
    }

    /// `Describe*`: the ids asked for (all must exist), the request's filters and one page.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn describe(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        ty: &str,
        ids_key: &str,
        id_field: &str,
        member: &str,
        mut items: Vec<Value>,
    ) -> Result<OpOutput, CloudError> {
        let ids = strings(input.body.get(ids_key));
        if let Some(gone) = ids
            .iter()
            .find(|id| !items.iter().any(|i| i[id_field] == id.as_str()))
        {
            let code = crate::resource(ty)
                .and_then(|r| r.hint("not_found_code"))
                .unwrap_or("NotFound");
            return Err(
                CloudError::not_found(format!("The ID '{gone}' does not exist")).with_code(code),
            );
        }
        if !ids.is_empty() {
            items.retain(|i| ids.iter().any(|id| i[id_field] == id.as_str()));
        }
        let f = filters(input);
        items.retain(|i| matches(i, &f));
        Ok(self.render(ctx, ty, &page(input, member, items)?))
    }

    /// The records of one type as a describe shows them.
    pub(crate) fn views(&self, ctx: &RequestContext, ty: &str) -> Vec<Value> {
        self.all(ctx, ty)
            .into_iter()
            .map(|r| shown(r.body))
            .collect()
    }
}

/// An IPv4 or IPv6 block; IPv4 addresses are held in the low 32 bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cidr {
    pub first: u128,
    pub len: u32,
    pub v6: bool,
}

impl Cidr {
    fn width(v6: bool) -> u32 {
        if v6 {
            128
        } else {
            32
        }
    }

    fn mask(len: u32, v6: bool) -> u128 {
        let w = Self::width(v6);
        let all = u128::MAX >> (128 - w);
        if len == 0 {
            0
        } else {
            all & (all << (w - len))
        }
    }

    /// A block written as `address/length`, with no bits set after the prefix.
    pub fn parse(s: &str) -> Result<Cidr, CloudError> {
        let wrong = || bad(&format!("Value ({s}) is not a valid CIDR block"));
        let (addr, len) = s.split_once('/').ok_or_else(wrong)?;
        let len: u32 = len.parse().map_err(|_| wrong())?;
        let (first, v6) = match (addr.parse::<Ipv4Addr>(), addr.parse::<Ipv6Addr>()) {
            (Ok(a), _) => (u128::from(u32::from(a)), false),
            (_, Ok(a)) => (u128::from(a), true),
            _ => return Err(wrong()),
        };
        if len > Self::width(v6) || first & Self::mask(len, v6) != first {
            return Err(wrong());
        }
        Ok(Cidr { first, len, v6 })
    }

    pub fn size(&self) -> u128 {
        1u128
            .checked_shl(Self::width(self.v6) - self.len)
            .unwrap_or(u128::MAX)
    }

    pub fn contains(&self, other: &Cidr) -> bool {
        self.v6 == other.v6
            && other.len >= self.len
            && other.first & Self::mask(self.len, self.v6) == self.first
    }

    pub fn has(&self, addr: u128) -> bool {
        addr & Self::mask(self.len, self.v6) == self.first
    }

    pub fn overlaps(&self, other: &Cidr) -> bool {
        self.contains(other) || other.contains(self)
    }

    pub fn address(&self, at: u128) -> String {
        let a = self.first + at;
        if self.v6 {
            Ipv6Addr::from(a).to_string()
        } else {
            Ipv4Addr::from(a as u32).to_string()
        }
    }
}

pub(crate) fn address(s: &str) -> Option<(u128, bool)> {
    match (s.parse::<Ipv4Addr>(), s.parse::<Ipv6Addr>()) {
        (Ok(a), _) => Some((u128::from(u32::from(a)), false)),
        (_, Ok(a)) => Some((u128::from(a), true)),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn cidr_arithmetic() {
        let vpc = Cidr::parse("10.0.0.0/16").unwrap();
        let subnet = Cidr::parse("10.0.1.0/24").unwrap();
        assert!(vpc.contains(&subnet) && !subnet.contains(&vpc) && vpc.overlaps(&subnet));
        assert_eq!(subnet.address(5), "10.0.1.5");
        assert!(Cidr::parse("10.0.1.1/24").is_err());
        let six = Cidr::parse("2600:1f16:1:100::/56").unwrap();
        assert!(six.contains(&Cidr::parse("2600:1f16:1:101::/64").unwrap()));
        assert!(!six.overlaps(&vpc));
    }
}
