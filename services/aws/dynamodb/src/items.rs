//! Item operations: single-item writes, queries, scans, batches and transactions.

use crate::attr::{self, to_key};
use crate::expr::{self, Action, Cond, Ctx, Item, Path};
use crate::{err, invalid, DynamoDb, Index, Table};
use mcle_engine_kvdoc::{Change, Key, Range, Record, Write, WriteError};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

const MAX_ITEM: usize = 400 * 1024;

fn ctx_of(body: &Value) -> Ctx<'_> {
    Ctx {
        names: body["ExpressionAttributeNames"].as_object(),
        values: body["ExpressionAttributeValues"].as_object(),
    }
}

fn parse<T>(what: &str, r: Result<T, String>) -> Result<T, CloudError> {
    r.map_err(|m| invalid(format!("Invalid {what}: {m}")))
}

fn condition(body: &Value) -> Result<Option<Cond>, CloudError> {
    match body["ConditionExpression"].as_str() {
        Some(s) => Ok(Some(parse(
            "ConditionExpression",
            expr::condition(s, &ctx_of(body)),
        )?)),
        None => Ok(None),
    }
}

fn projection(body: &Value) -> Result<Option<Vec<Path>>, CloudError> {
    match body["ProjectionExpression"].as_str() {
        Some(s) => Ok(Some(parse(
            "ProjectionExpression",
            expr::projection(s, &ctx_of(body)),
        )?)),
        None => match body["AttributesToGet"].as_array() {
            Some(a) => Ok(Some(
                a.iter()
                    .filter_map(Value::as_str)
                    .map(|n| vec![expr::Seg::Name(n.to_string())])
                    .collect(),
            )),
            None => Ok(None),
        },
    }
}

fn failed(old: Option<&Record>, body: &Value) -> CloudError {
    let mut e = err(
        ErrorKind::Conflict,
        "ConditionalCheckFailedException",
        "The conditional request failed",
    );
    if body["ReturnValuesOnConditionCheckFailure"] == "ALL_OLD" {
        if let Some(o) = old {
            e = e.with_details(json!({"fields": {"Item": o.doc}}));
        }
    }
    e
}

fn doc(r: &Record) -> Item {
    r.doc.as_object().cloned().unwrap_or_default()
}

/// What one write request does, once validated against its table.
pub(crate) struct Planned {
    table: Table,
    pk: Key,
    sk: Option<Key>,
    key: Item,
    cond: Option<Cond>,
    act: Act,
    body: Value,
}

enum Act {
    Put(Item),
    Delete,
    Update(Vec<Action>),
    Check,
}

impl Planned {
    /// Whether the condition holds for the current item.
    fn holds(&self, old: Option<&Record>) -> Result<bool, CloudError> {
        match &self.cond {
            Some(c) => {
                let item = old.map(doc).unwrap_or_default();
                expr::check(&item, c)
                    .map_err(|m| invalid(format!("Invalid ConditionExpression: {m}")))
            }
            None => Ok(true),
        }
    }

    fn decide(&self, old: Option<&Record>) -> Result<Change, CloudError> {
        if !self.holds(old)? {
            return Err(failed(old, &self.body));
        }
        Ok(match &self.act {
            Act::Check => Change::Keep,
            Act::Delete => Change::Delete,
            Act::Put(item) => stored(&self.table, item.clone())?,
            Act::Update(actions) => {
                let base = old.map(doc).unwrap_or_else(|| self.key.clone());
                let next = expr::apply(&base, actions)
                    .map_err(|m| invalid(format!("Invalid UpdateExpression: {m}")))?;
                for v in next.values() {
                    attr::validate(v).map_err(|m| {
                        invalid(format!("One or more parameter values were invalid: {m}"))
                    })?;
                }
                stored(&self.table, next)?
            }
        })
    }
}

fn attr_type(t: &Table, name: &str) -> Option<String> {
    t.record.body["AttributeDefinitions"]
        .as_array()?
        .iter()
        .find(|d| d["AttributeName"] == name)
        .and_then(|d| d["AttributeType"].as_str())
        .map(str::to_string)
}

fn key_value(t: &Table, item: &Item, name: &str, what: &str) -> Result<Option<Key>, CloudError> {
    let Some(v) = item.get(name) else {
        return Ok(None);
    };
    let want = attr_type(t, name).unwrap_or_else(|| "S".into());
    let got = attr::type_of(v);
    if got != want {
        return Err(invalid(format!(
            "One or more parameter values were invalid: Type mismatch for {what}; key: {name} expected: {want} actual: {got}"
        )));
    }
    let k = to_key(v).ok_or_else(|| invalid("Invalid key value"))?;
    if matches!(&k, Key::S(s) if s.is_empty()) || matches!(&k, Key::B(b) if b.is_empty()) {
        return Err(invalid(format!(
            "One or more parameter values are not valid. The AttributeValue for a key attribute cannot contain an empty {} value. Key: {name}",
            if got == "S" { "string" } else { "binary" }
        )));
    }
    Ok(Some(k))
}

/// The record to store for an item: its index keys and expiry.
fn stored(t: &Table, item: Item) -> Result<Change, CloudError> {
    if attr::item_size(&item) > MAX_ITEM {
        return Err(invalid("Item size has exceeded the maximum allowed size"));
    }
    let mut index = BTreeMap::new();
    for i in &t.indexes {
        let pk = key_value(t, &item, &i.pk, "Index Key")?;
        let sk = match &i.sk {
            Some(s) => match key_value(t, &item, s, "Index Key")? {
                Some(k) => Some(k),
                None => continue,
            },
            None => None,
        };
        if let Some(pk) = pk {
            index.insert(i.name.clone(), (pk, sk));
        }
    }
    let expires = expiry(t, &item);
    Ok(Change::Put {
        doc: Value::Object(item),
        index,
        expires,
    })
}

fn expiry(t: &Table, item: &Item) -> Option<i64> {
    let n = item.get(t.ttl.as_deref()?)?.get("N")?.as_str()?;
    n.split('.').next()?.parse::<i64>().ok()
}

/// The table keys an item or key map holds, checking they are exactly the key schema when
/// `exact`.
fn keys(t: &Table, item: &Item, exact: bool) -> Result<(Key, Option<Key>), CloudError> {
    let mismatch = || invalid("The provided key element does not match the schema");
    if exact && item.len() != t.key_names().len() {
        return Err(mismatch());
    }
    let pk = match key_value(t, item, &t.pk, "key") {
        Ok(Some(k)) => k,
        Ok(None) if exact => return Err(mismatch()),
        Ok(None) => {
            return Err(invalid(format!(
                "One or more parameter values were invalid: Missing the key {} in the item",
                t.pk
            )))
        }
        Err(e) if exact && e.message.contains("Type mismatch") => return Err(mismatch()),
        Err(e) => return Err(e),
    };
    let sk = match &t.sk {
        Some(s) => match key_value(t, item, s, "key") {
            Ok(Some(k)) => Some(k),
            Ok(None) if exact => return Err(mismatch()),
            Ok(None) => {
                return Err(invalid(format!(
                    "One or more parameter values were invalid: Missing the key {s} in the item"
                )))
            }
            Err(e) if exact && e.message.contains("Type mismatch") => return Err(mismatch()),
            Err(e) => return Err(e),
        },
        None => None,
    };
    Ok((pk, sk))
}

fn item_map(v: &Value, what: &str) -> Result<Item, CloudError> {
    let m = v
        .as_object()
        .cloned()
        .ok_or_else(|| invalid(format!("1 validation error detected: Value null at '{what}' failed to satisfy constraint: Member must not be null")))?;
    for (k, x) in &m {
        attr::validate(x).map_err(|e| {
            invalid(format!(
                "One or more parameter values were invalid: {e}; attribute: {k}"
            ))
        })?;
    }
    Ok(m)
}

fn index_items(t: &Table, idx: Option<&Index>, item: Item) -> Item {
    let Some(i) = idx else { return item };
    if i.projection == "ALL" {
        return item;
    }
    let mut keep: Vec<&str> = t.key_names();
    keep.push(&i.pk);
    if let Some(s) = &i.sk {
        keep.push(s);
    }
    if i.projection == "INCLUDE" {
        keep.extend(i.include.iter().map(String::as_str));
    }
    item.into_iter()
        .filter(|(k, _)| keep.contains(&k.as_str()))
        .collect()
}

fn last_key(t: &Table, idx: Option<&Index>, item: &Item) -> Value {
    let mut names: Vec<&str> = t.key_names();
    if let Some(i) = idx {
        names.push(&i.pk);
        if let Some(s) = &i.sk {
            names.push(s);
        }
    }
    let m: Map<String, Value> = names
        .into_iter()
        .filter_map(|n| item.get(n).map(|v| (n.to_string(), v.clone())))
        .collect();
    Value::Object(m)
}

fn consumed(body: &Value, table: &str, units: f64) -> Option<Value> {
    match body["ReturnConsumedCapacity"].as_str() {
        Some("TOTAL") => Some(json!({"TableName": table, "CapacityUnits": units})),
        Some("INDEXES") => Some(
            json!({"TableName": table, "CapacityUnits": units, "Table": {"CapacityUnits": units}}),
        ),
        _ => None,
    }
}

fn with_consumed(mut out: Value, body: &Value, table: &str, units: f64) -> Value {
    if let Some(c) = consumed(body, table, units) {
        out["ConsumedCapacity"] = c;
    }
    out
}

impl DynamoDb {
    pub(crate) fn expire(&self, ctx: &RequestContext, t: &Table) {
        if t.ttl.is_some() {
            self.items.expire(&ctx.sandbox, &t.container);
        }
    }

    /// Recomputes every item's index keys and expiry after the table's indexes or TTL change.
    pub(crate) fn reindex(&self, ctx: &RequestContext, t: &Table) -> Result<(), CloudError> {
        self.items
            .reindex(&ctx.sandbox, &t.container, |r| match stored(t, doc(r)) {
                Ok(Change::Put { index, expires, .. }) => (index, expires),
                _ => (BTreeMap::new(), None),
            })
            .map_err(|e| invalid(e.message))
    }

    fn plan(&self, ctx: &RequestContext, kind: &str, req: &Value) -> Result<Planned, CloudError> {
        let table = self.table(ctx, req["TableName"].as_str().unwrap_or_default())?;
        let cond = condition(req)?;
        let (key, act) = match kind {
            "Put" => {
                let item = item_map(&req["Item"], "item")?;
                let (pk, sk) = keys(&table, &item, false)?;
                let key: Item = table
                    .key_names()
                    .iter()
                    .filter_map(|n| item.get(*n).map(|v| (n.to_string(), v.clone())))
                    .collect();
                return Ok(Planned {
                    table,
                    pk,
                    sk,
                    key,
                    cond,
                    act: Act::Put(item),
                    body: req.clone(),
                });
            }
            "Delete" => (item_map(&req["Key"], "key")?, Act::Delete),
            "ConditionCheck" => {
                if cond.is_none() {
                    return Err(invalid(
                        "The ConditionExpression is required for a ConditionCheck",
                    ));
                }
                (item_map(&req["Key"], "key")?, Act::Check)
            }
            _ => {
                let key = item_map(&req["Key"], "key")?;
                let actions = match req["UpdateExpression"].as_str() {
                    Some(s) => parse("UpdateExpression", expr::update(s, &ctx_of(req)))?,
                    None => Vec::new(),
                };
                for p in expr::set_paths(&actions) {
                    if table.key_names().contains(&expr::first_name(p)) {
                        return Err(invalid(format!(
                            "One or more parameter values were invalid: Cannot update attribute {}. This attribute is part of the key",
                            expr::first_name(p)
                        )));
                    }
                }
                (key, Act::Update(actions))
            }
        };
        let (pk, sk) = keys(&table, &key, true)?;
        Ok(Planned {
            table,
            pk,
            sk,
            key,
            cond,
            act,
            body: req.clone(),
        })
    }

    fn apply(
        &self,
        ctx: &RequestContext,
        plans: Vec<Planned>,
    ) -> Result<Vec<mcle_engine_kvdoc::Written>, CloudError> {
        let writes: Vec<Write<'_, CloudError>> = plans
            .iter()
            .map(|p| Write {
                container: p.table.container.clone(),
                pk: p.pk.clone(),
                sk: p.sk.clone(),
                decide: Box::new(move |old| p.decide(old)),
            })
            .collect();
        self.items.write(&ctx.sandbox, writes).map_err(|e| match e {
            WriteError::Refused(_, e) => e,
            WriteError::Duplicate(_) => {
                invalid("Transaction request cannot include multiple operations on one item")
            }
            WriteError::Store(e) => e,
        })
    }

    fn single(&self, ctx: &RequestContext, op: &str, body: &Value) -> Result<Value, CloudError> {
        let kind = op.trim_end_matches("Item");
        let plan = self.plan(ctx, kind, body)?;
        let rv = body["ReturnValues"].as_str().unwrap_or("NONE");
        let allowed: &[&str] = match kind {
            "Update" => &["NONE", "ALL_OLD", "UPDATED_OLD", "ALL_NEW", "UPDATED_NEW"],
            _ => &["NONE", "ALL_OLD"],
        };
        if !allowed.contains(&rv) {
            return Err(invalid(format!(
                "ReturnValues can only be {} when calling {op}",
                allowed.join(" or ")
            )));
        }
        let touched: Vec<String> = match &plan.act {
            Act::Update(a) => expr::set_paths(a)
                .iter()
                .map(|p| expr::first_name(p).to_string())
                .collect(),
            _ => Vec::new(),
        };
        let name = plan.table.name.clone();
        let written = self.apply(ctx, vec![plan])?;
        let w = &written[0];
        let pick = |r: &Option<Record>, only: bool| -> Option<Value> {
            let d = r.as_ref().map(doc)?;
            let d: Item = if only {
                d.into_iter().filter(|(k, _)| touched.contains(k)).collect()
            } else {
                d
            };
            (!d.is_empty()).then_some(Value::Object(d))
        };
        let attrs = match rv {
            "ALL_OLD" => pick(&w.old, false),
            "UPDATED_OLD" => pick(&w.old, true),
            "ALL_NEW" => pick(&w.new, false),
            "UPDATED_NEW" => pick(&w.new, true),
            _ => None,
        };
        let mut out = json!({});
        if let Some(a) = attrs {
            out["Attributes"] = a;
        }
        Ok(with_consumed(out, body, &name, 1.0))
    }

    fn get_item(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let t = self.table(ctx, body["TableName"].as_str().unwrap_or_default())?;
        let key = item_map(&body["Key"], "key")?;
        let (pk, sk) = keys(&t, &key, true)?;
        let proj = projection(body)?;
        let mut out = json!({});
        if let Some(r) = self.items.get(&ctx.sandbox, &t.container, &pk, sk.as_ref()) {
            let item = doc(&r);
            let item = match &proj {
                Some(p) => expr::project(&item, p),
                None => item,
            };
            out["Item"] = Value::Object(item);
        }
        Ok(with_consumed(out, body, &t.name, 0.5))
    }

    /// Key condition: the partition key value and the sort key range.
    fn key_condition(
        t: &Table,
        idx: Option<&Index>,
        body: &Value,
    ) -> Result<(Key, Range), CloudError> {
        let (pk_name, sk_name) = match idx {
            Some(i) => (i.pk.as_str(), i.sk.as_deref()),
            None => (t.pk.as_str(), t.sk.as_deref()),
        };
        let s = body["KeyConditionExpression"]
            .as_str()
            .ok_or_else(|| invalid("Either the KeyConditions or KeyConditionExpression parameter must be specified in the request."))?;
        let c = parse("KeyConditionExpression", expr::condition(s, &ctx_of(body)))?;
        let mut parts = Vec::new();
        fn flatten(c: Cond, out: &mut Vec<Cond>) -> Result<(), CloudError> {
            match c {
                Cond::And(a, b) => {
                    flatten(*a, out)?;
                    flatten(*b, out)
                }
                Cond::Or(..) | Cond::Not(..) | Cond::In(..) => Err(invalid(
                    "Invalid operator used in KeyConditionExpression: OR",
                )),
                c => {
                    out.push(c);
                    Ok(())
                }
            }
        }
        flatten(c, &mut parts)?;
        let key = |v: &Value, name: &str| -> Result<Key, CloudError> {
            let want = attr_type(t, name).unwrap_or_else(|| "S".into());
            if attr::type_of(v) != want {
                return Err(invalid("One or more parameter values were invalid: Condition parameter type does not match schema type"));
            }
            to_key(v).ok_or_else(|| invalid("Invalid key condition value"))
        };
        let path_name = |o: &expr::Operand| match o {
            expr::Operand::Path(p) if p.len() == 1 => Some(expr::first_name(p).to_string()),
            _ => None,
        };
        let value = |o: &expr::Operand| match o {
            expr::Operand::Value(v) => Some(v.clone()),
            _ => None,
        };
        let mut pk = None;
        let mut range = Range::All;
        for p in &parts {
            match p {
                Cond::Cmp(a, op, b) => {
                    let (n, v, op) = match (path_name(a), value(b)) {
                        (Some(n), Some(v)) => (n, v, *op),
                        _ => match (path_name(b), value(a)) {
                            (Some(n), Some(v)) => (n, v, match *op { "<" => ">", ">" => "<", "<=" => ">=", ">=" => "<=", o => o }),
                            _ => return Err(invalid("Invalid KeyConditionExpression: The expression must compare a key attribute with a value")),
                        },
                    };
                    if n == pk_name && op == "=" && pk.is_none() {
                        pk = Some(key(&v, &n)?);
                    } else if Some(n.as_str()) == sk_name {
                        let k = key(&v, &n)?;
                        range = match op {
                            "=" => Range::Eq(k),
                            "<" => Range::Lt(k),
                            "<=" => Range::Le(k),
                            ">" => Range::Gt(k),
                            ">=" => Range::Ge(k),
                            _ => {
                                return Err(invalid(
                                    "Invalid operator used in KeyConditionExpression: <>",
                                ))
                            }
                        };
                    } else if n == pk_name {
                        return Err(invalid("Query key condition not supported"));
                    } else {
                        return Err(invalid(format!(
                            "Query condition missed key schema element: {}",
                            sk_name.unwrap_or(pk_name)
                        )));
                    }
                }
                Cond::Between(a, lo, hi)
                    if path_name(a).as_deref() == sk_name && sk_name.is_some() =>
                {
                    let n = sk_name.unwrap_or_default();
                    let (lo, hi) = (
                        key(
                            &value(lo).ok_or_else(|| invalid("Invalid KeyConditionExpression"))?,
                            n,
                        )?,
                        key(
                            &value(hi).ok_or_else(|| invalid("Invalid KeyConditionExpression"))?,
                            n,
                        )?,
                    );
                    if lo > hi {
                        return Err(invalid("Invalid KeyConditionExpression: The BETWEEN operator requires upper bound to be greater than or equal to lower bound"));
                    }
                    range = Range::Between(lo, hi);
                }
                Cond::Func(f, args)
                    if f == "begins_with"
                        && args.first().and_then(path_name).as_deref() == sk_name
                        && sk_name.is_some() =>
                {
                    let v = args
                        .get(1)
                        .and_then(value)
                        .ok_or_else(|| invalid("Invalid KeyConditionExpression"))?;
                    range = Range::Prefix(key(&v, sk_name.unwrap_or_default())?);
                }
                _ => {
                    return Err(invalid(
                        "Invalid KeyConditionExpression: unsupported condition on key",
                    ))
                }
            }
        }
        let pk = pk.ok_or_else(|| {
            invalid(format!(
                "Query condition missed key schema element: {pk_name}"
            ))
        })?;
        Ok((pk, range))
    }

    fn read_many(
        &self,
        t: &Table,
        idx: Option<&Index>,
        mut records: Vec<Record>,
        body: &Value,
    ) -> Result<Value, CloudError> {
        if let Some(start) = body.get("ExclusiveStartKey").filter(|v| v.is_object()) {
            let start = item_map(start, "exclusiveStartKey")?;
            let (pk, sk) = keys(t, &start, false)?;
            if let Some(pos) = records.iter().position(|r| r.pk == pk && r.sk == sk) {
                records.drain(..=pos);
            } else {
                let at = records
                    .iter()
                    .position(|r| {
                        (r.pk.clone(), r.sk.clone()) > (pk.clone(), sk.clone()) && idx.is_none()
                    })
                    .unwrap_or(records.len());
                records.drain(..at);
            }
        }
        let limit = body["Limit"].as_u64().map(|n| n as usize);
        if limit == Some(0) {
            return Err(invalid("1 validation error detected: Value '0' at 'limit' failed to satisfy constraint: Member must have value greater than or equal to 1"));
        }
        let more = limit.is_some_and(|n| records.len() > n);
        if let Some(n) = limit {
            records.truncate(n);
        }
        let filter = match body["FilterExpression"].as_str() {
            Some(s) => Some(parse(
                "FilterExpression",
                expr::condition(s, &ctx_of(body)),
            )?),
            None => None,
        };
        let proj = projection(body)?;
        let scanned = records.len();
        let mut items = Vec::new();
        for r in &records {
            let item = index_items(t, idx, doc(r));
            if let Some(f) = &filter {
                if !expr::check(&item, f)
                    .map_err(|m| invalid(format!("Invalid FilterExpression: {m}")))?
                {
                    continue;
                }
            }
            items.push(match &proj {
                Some(p) => Value::Object(expr::project(&item, p)),
                None => Value::Object(item),
            });
        }
        let mut out = json!({"Count": items.len(), "ScannedCount": scanned});
        if body["Select"] != "COUNT" {
            out["Items"] = json!(items);
        }
        if more {
            if let Some(r) = records.last() {
                out["LastEvaluatedKey"] = last_key(t, idx, &doc(r));
            }
        }
        Ok(with_consumed(out, body, &t.name, 0.5))
    }

    fn query(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let t = self.table(ctx, body["TableName"].as_str().unwrap_or_default())?;
        let idx = match body["IndexName"].as_str() {
            Some(n) => Some(t.index(n)?.clone()),
            None => None,
        };
        let (pk, range) = Self::key_condition(&t, idx.as_ref(), body)?;
        let mut records = self.items.partition(
            &ctx.sandbox,
            &t.container,
            idx.as_ref().map(|i| i.name.as_str()),
            &pk,
            &range,
        );
        if body["ScanIndexForward"] == false {
            records.reverse();
        }
        self.read_many(&t, idx.as_ref(), records, body)
    }

    fn scan(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let t = self.table(ctx, body["TableName"].as_str().unwrap_or_default())?;
        let idx = match body["IndexName"].as_str() {
            Some(n) => Some(t.index(n)?.clone()),
            None => None,
        };
        let mut records = self.items.scan(
            &ctx.sandbox,
            &t.container,
            idx.as_ref().map(|i| i.name.as_str()),
        );
        if let (Some(seg), Some(total)) = (body["Segment"].as_u64(), body["TotalSegments"].as_u64())
        {
            if seg >= total {
                return Err(invalid("The Segment parameter is zero-based and must be less than parameter TotalSegments"));
            }
            records.retain(|r| {
                let h = serde_json::to_vec(&r.pk)
                    .unwrap_or_default()
                    .iter()
                    .fold(0u64, |a, b| a.wrapping_mul(31).wrapping_add(u64::from(*b)));
                h % total == seg
            });
        }
        self.read_many(&t, idx.as_ref(), records, body)
    }

    fn batch_get(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let reqs = body["RequestItems"]
            .as_object()
            .ok_or_else(|| invalid("RequestItems is required"))?;
        let total: usize = reqs
            .values()
            .map(|r| r["Keys"].as_array().map_or(0, Vec::len))
            .sum();
        if total > 100 {
            return Err(invalid(
                "Too many items requested for the BatchGetItem call",
            ));
        }
        let mut responses = Map::new();
        let mut caps = Vec::new();
        for (name, r) in reqs {
            let t = self.table(ctx, name)?;
            let proj = projection(r)?;
            let mut seen: Vec<(Key, Option<Key>)> = Vec::new();
            let mut found = Vec::new();
            for k in r["Keys"].as_array().into_iter().flatten() {
                let key = item_map(k, "keys")?;
                let ks = keys(&t, &key, true)?;
                if seen.contains(&ks) {
                    return Err(invalid("Provided list of item keys contains duplicates"));
                }
                if let Some(rec) = self
                    .items
                    .get(&ctx.sandbox, &t.container, &ks.0, ks.1.as_ref())
                {
                    let item = doc(&rec);
                    found.push(Value::Object(match &proj {
                        Some(p) => expr::project(&item, p),
                        None => item,
                    }));
                }
                seen.push(ks);
            }
            responses.insert(name.clone(), json!(found));
            caps.extend(consumed(body, name, 0.5 * seen.len() as f64));
        }
        let mut out = json!({"Responses": responses, "UnprocessedKeys": {}});
        if !caps.is_empty() {
            out["ConsumedCapacity"] = json!(caps);
        }
        Ok(out)
    }

    fn batch_write(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let reqs = body["RequestItems"]
            .as_object()
            .ok_or_else(|| invalid("RequestItems is required"))?;
        let total: usize = reqs
            .values()
            .map(|r| r.as_array().map_or(0, Vec::len))
            .sum();
        if total > 25 {
            return Err(invalid(
                "Too many items requested for the BatchWriteItem call",
            ));
        }
        let mut plans = Vec::new();
        let mut caps = Vec::new();
        for (name, rs) in reqs {
            let mut n = 0;
            for r in rs.as_array().into_iter().flatten() {
                let (kind, mut req) = if let Some(p) = r.get("PutRequest") {
                    ("Put", p.clone())
                } else if let Some(d) = r.get("DeleteRequest") {
                    ("Delete", d.clone())
                } else {
                    return Err(invalid(
                        "Each WriteRequest must contain PutRequest or DeleteRequest",
                    ));
                };
                req["TableName"] = json!(name);
                plans.push(self.plan(ctx, kind, &req)?);
                n += 1;
            }
            caps.extend(consumed(body, name, n as f64));
        }
        for (i, p) in plans.iter().enumerate() {
            if plans[..i]
                .iter()
                .any(|q| q.table.container == p.table.container && q.pk == p.pk && q.sk == p.sk)
            {
                return Err(invalid("Provided list of item keys contains duplicates"));
            }
        }
        self.apply(ctx, plans)?;
        let mut out = json!({"UnprocessedItems": {}});
        if !caps.is_empty() {
            out["ConsumedCapacity"] = json!(caps);
        }
        Ok(out)
    }

    fn transact_write(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let ops = body["TransactItems"]
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or_else(|| invalid("1 validation error detected: Value null at 'transactItems' failed to satisfy constraint: Member must not be null"))?;
        if ops.len() > 100 {
            return Err(invalid("Member must have length less than or equal to 100"));
        }
        let mut plans = Vec::new();
        for o in ops {
            let (kind, req) = o
                .as_object()
                .and_then(|m| m.iter().next())
                .ok_or_else(|| invalid("Each TransactWriteItem must contain one operation"))?;
            plans.push(self.plan(ctx, kind, req)?);
        }
        for (i, p) in plans.iter().enumerate() {
            if plans[..i]
                .iter()
                .any(|q| q.table.container == p.table.container && q.pk == p.pk && q.sk == p.sk)
            {
                return Err(invalid(
                    "Transaction request cannot include multiple operations on one item",
                ));
            }
        }
        let mut reasons = Vec::new();
        let mut failed_any = false;
        for p in &plans {
            let old = self
                .items
                .get(&ctx.sandbox, &p.table.container, &p.pk, p.sk.as_ref());
            if p.holds(old.as_ref())? {
                reasons.push(json!({"Code": "None"}));
            } else {
                failed_any = true;
                let mut r = json!({"Code": "ConditionalCheckFailed", "Message": "The conditional request failed"});
                if p.body["ReturnValuesOnConditionCheckFailure"] == "ALL_OLD" {
                    if let Some(o) = &old {
                        r["Item"] = o.doc.clone();
                    }
                }
                reasons.push(r);
            }
        }
        let cancelled = |reasons: Vec<Value>| {
            let codes: Vec<&str> = reasons
                .iter()
                .map(|r| r["Code"].as_str().unwrap_or("None"))
                .collect();
            err(
                ErrorKind::Conflict,
                "TransactionCanceledException",
                format!("Transaction cancelled, please refer cancellation reasons for specific reasons [{}]", codes.join(", ")),
            )
            .with_details(json!({"fields": {"CancellationReasons": reasons}}))
        };
        if failed_any {
            return Err(cancelled(reasons));
        }
        let names: Vec<String> = plans.iter().map(|p| p.table.name.clone()).collect();
        match self.apply(ctx, plans) {
            Ok(_) => {}
            Err(e) if e.code == "ConditionalCheckFailedException" => {
                return Err(cancelled(vec![json!({"Code": "ConditionalCheckFailed"})]))
            }
            Err(e) => return Err(e),
        }
        let mut out = json!({});
        let caps: Vec<Value> = names
            .iter()
            .filter_map(|n| consumed(body, n, 2.0))
            .collect();
        if !caps.is_empty() {
            out["ConsumedCapacity"] = json!(caps);
        }
        Ok(out)
    }

    fn transact_get(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let ops = body["TransactItems"]
            .as_array()
            .ok_or_else(|| invalid("TransactItems is required"))?;
        if ops.len() > 100 {
            return Err(invalid("Member must have length less than or equal to 100"));
        }
        let mut out = Vec::new();
        for o in ops {
            let g = &o["Get"];
            let r = self.get_item(ctx, g)?;
            out.push(match r.get("Item") {
                Some(i) => json!({"Item": i}),
                None => json!({}),
            });
        }
        Ok(json!({"Responses": out}))
    }

    pub(crate) fn items_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        match op {
            "PutItem" | "DeleteItem" | "UpdateItem" => self.single(ctx, op, body),
            "GetItem" => self.get_item(ctx, body),
            "Query" => self.query(ctx, body),
            "Scan" => self.scan(ctx, body),
            "BatchGetItem" => self.batch_get(ctx, body),
            "BatchWriteItem" => self.batch_write(ctx, body),
            "TransactWriteItems" => self.transact_write(ctx, body),
            "TransactGetItems" => self.transact_get(ctx, body),
            _ => Err(err(
                ErrorKind::NotImplemented,
                "UnknownOperationException",
                format!("{op} is not implemented"),
            )),
        }
    }
}
