//! Fleet indexing over the registry, and the dynamic thing groups defined by its queries.

use crate::common::{all, check_name, compact, exists, invalid, load, page, save, Req, R};
use crate::things::expect_version;
use crate::Iot;
use mcle_sdk::CloudError;
use serde_json::{json, Value};

const THINGS_INDEX: &str = "AWS_Things";
const GROUPS_INDEX: &str = "AWS_ThingGroups";
const QUERY_VERSION: &str = "2017-09-30";
const MAX_NESTING: usize = 16;

fn bad_query(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidQueryException")
}

fn not_ready(index: &str) -> CloudError {
    CloudError::invalid(format!(
        "Index {index} is not ready: turn indexing on with UpdateIndexingConfiguration"
    ))
    .with_code("IndexNotReadyException")
}

#[derive(Debug)]
pub enum Query {
    All,
    Term { field: String, test: Test },
    Not(Box<Query>),
    And(Vec<Query>),
    Or(Vec<Query>),
}

#[derive(Debug)]
pub enum Test {
    /// A value, in which `*` and `?` are wildcards.
    Like(String),
    Range(Option<(f64, bool)>, Option<(f64, bool)>),
}

/// The fields of one record; `attributes.<name>` is read from `attributes`.
pub type Fields<'a> = &'a dyn Fn(&str) -> Vec<String>;

impl Query {
    pub fn matches(&self, fields: Fields) -> bool {
        match self {
            Query::All => true,
            Query::Not(q) => !q.matches(fields),
            Query::And(all) => all.iter().all(|q| q.matches(fields)),
            Query::Or(any) => any.iter().any(|q| q.matches(fields)),
            Query::Term { field, test } => fields(field).iter().any(|v| match test {
                Test::Like(pattern) => like(pattern.as_bytes(), v.as_bytes()),
                Test::Range(low, high) => v.parse::<f64>().is_ok_and(|n| {
                    low.is_none_or(|(l, inclusive)| n > l || (inclusive && n == l))
                        && high.is_none_or(|(h, inclusive)| n < h || (inclusive && n == h))
                }),
            }),
        }
    }
}

fn like(pattern: &[u8], value: &[u8]) -> bool {
    let (mut p, mut v, mut star, mut mark) = (0, 0, None, 0);
    while v < value.len() {
        if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == value[v]) {
            p += 1;
            v += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            mark = v;
            p += 1;
        } else if let Some(s) = star {
            p = s + 1;
            mark += 1;
            v = mark;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == b'*')
}

/// Splits at spaces and parentheses, keeping quoted text and ranges whole.
fn tokens(text: &str) -> R<Vec<String>> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut closing = None;
    for c in text.chars() {
        match closing {
            Some(end) => {
                if end != '"' {
                    current.push(c);
                    if c == ']' || c == '}' {
                        closing = None;
                    }
                } else if c == '"' {
                    closing = None;
                } else {
                    current.push(c);
                }
            }
            None => match c {
                '"' => closing = Some('"'),
                '[' | '{' => {
                    current.push(c);
                    closing = Some(']');
                }
                '(' | ')' => {
                    if !current.is_empty() {
                        out.push(std::mem::take(&mut current));
                    }
                    out.push(c.to_string());
                }
                c if c.is_whitespace() => {
                    if !current.is_empty() {
                        out.push(std::mem::take(&mut current));
                    }
                }
                c => current.push(c),
            },
        }
    }
    if closing.is_some() {
        return Err(bad_query("unterminated quote or range"));
    }
    if !current.is_empty() {
        out.push(current);
    }
    Ok(out)
}

fn number(text: &str) -> R<f64> {
    text.parse()
        .map_err(|_| bad_query(format!("{text} is not a number")))
}

fn term(token: &str, known: &dyn Fn(&str) -> bool) -> R<Query> {
    if token == "*" {
        return Ok(Query::All);
    }
    let (field, test) = if let Some((field, value)) = token.split_once(':') {
        let test = if value.starts_with(['[', '{']) {
            let inner = &value[1..value.len() - 1];
            let (low, high) = inner
                .split_once(" TO ")
                .ok_or_else(|| bad_query("a range is [low TO high]"))?;
            let bound = |t: &str, inclusive| -> R<Option<(f64, bool)>> {
                match t.trim() {
                    "*" => Ok(None),
                    t => Ok(Some((number(t)?, inclusive))),
                }
            };
            Test::Range(
                bound(low, value.starts_with('['))?,
                bound(high, value.ends_with(']'))?,
            )
        } else if value.is_empty() {
            return Err(bad_query(format!("{field} needs a value")));
        } else {
            Test::Like(value.to_string())
        };
        (field, test)
    } else if let Some(at) = token.find(['<', '>']) {
        let (field, rest) = token.split_at(at);
        let inclusive = rest[1..].starts_with('=');
        let bound = Some((number(&rest[1 + usize::from(inclusive)..])?, inclusive));
        let test = if rest.starts_with('>') {
            Test::Range(bound, None)
        } else {
            Test::Range(None, bound)
        };
        (field, test)
    } else {
        return Err(bad_query(format!(
            "MCLE searches named fields only: write field:value, not {token}"
        )));
    };
    if !known(field) {
        return Err(bad_query(format!("{field} is not an indexed field")));
    }
    Ok(Query::Term {
        field: field.to_string(),
        test,
    })
}

struct Parser<'a> {
    tokens: Vec<String>,
    at: usize,
    known: &'a dyn Fn(&str) -> bool,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&str> {
        self.tokens.get(self.at).map(String::as_str)
    }

    fn or(&mut self, depth: usize) -> R<Query> {
        let mut any = vec![self.and(depth)?];
        while self.peek() == Some("OR") {
            self.at += 1;
            any.push(self.and(depth)?);
        }
        Ok(if any.len() == 1 {
            any.remove(0)
        } else {
            Query::Or(any)
        })
    }

    fn and(&mut self, depth: usize) -> R<Query> {
        let mut all = vec![self.unary(depth)?];
        while !matches!(self.peek(), None | Some("OR" | ")")) {
            if self.peek() == Some("AND") {
                self.at += 1;
            }
            all.push(self.unary(depth)?);
        }
        Ok(if all.len() == 1 {
            all.remove(0)
        } else {
            Query::And(all)
        })
    }

    fn unary(&mut self, depth: usize) -> R<Query> {
        if depth > MAX_NESTING {
            return Err(bad_query("the query nests too deeply"));
        }
        let token = self
            .peek()
            .ok_or_else(|| bad_query("the query ends early"))?
            .to_string();
        self.at += 1;
        match token.as_str() {
            "NOT" => Ok(Query::Not(Box::new(self.unary(depth + 1)?))),
            "(" => {
                let inner = self.or(depth + 1)?;
                if self.peek() != Some(")") {
                    return Err(bad_query("unbalanced parentheses"));
                }
                self.at += 1;
                Ok(inner)
            }
            ")" | "AND" | "OR" => Err(bad_query(format!("unexpected {token}"))),
            t => match t.strip_prefix('-') {
                Some(rest) => Ok(Query::Not(Box::new(term(rest, self.known)?))),
                None => term(t, self.known),
            },
        }
    }
}

pub fn parse(text: &str, known: &dyn Fn(&str) -> bool) -> R<Query> {
    let mut parser = Parser {
        tokens: tokens(text)?,
        at: 0,
        known,
    };
    let query = parser.or(0)?;
    if parser.peek().is_some() {
        return Err(bad_query("unbalanced parentheses"));
    }
    Ok(query)
}

fn thing_field(field: &str) -> bool {
    matches!(
        field,
        "thingName" | "thingId" | "thingTypeName" | "thingGroupNames"
    ) || field
        .strip_prefix("attributes.")
        .is_some_and(|a| !a.is_empty())
}

fn group_field(field: &str) -> bool {
    matches!(
        field,
        "thingGroupName" | "thingGroupId" | "thingGroupDescription" | "parentGroupNames"
    ) || field
        .strip_prefix("attributes.")
        .is_some_and(|a| !a.is_empty())
}

fn text(v: &Value) -> Vec<String> {
    v.as_str().map(str::to_string).into_iter().collect()
}

pub fn thing_matches(query: &Query, name: &str, thing: &Value) -> bool {
    query.matches(&|field| match field {
        "thingName" => vec![name.to_string()],
        "thingId" => text(&thing["id"]),
        "thingTypeName" => text(&thing["type"]),
        "thingGroupNames" => Iot::groups_of(thing),
        other => match other.strip_prefix("attributes.") {
            Some(a) => text(&thing["attributes"][a]),
            None => Vec::new(),
        },
    })
}

impl Iot {
    fn indexing(&self, req: &Req) -> Value {
        self.indexing
            .get(&req.ctx.sandbox, &req.key(""))
            .unwrap_or_else(|| {
                json!({
                    "thingIndexingConfiguration": {
                        "thingIndexingMode": "OFF",
                        "thingConnectivityIndexingMode": "OFF",
                    },
                    "thingGroupIndexingConfiguration": { "thingGroupIndexingMode": "OFF" },
                })
            })
    }

    fn things_indexed(&self, req: &Req) -> bool {
        self.indexing(req)["thingIndexingConfiguration"]["thingIndexingMode"] == "REGISTRY"
    }

    fn update_indexing(&self, req: &Req) -> R<Value> {
        let mut config = self.indexing(req);
        let things = &req.body()["thingIndexingConfiguration"];
        if !things.is_null() {
            match things["thingIndexingMode"].as_str() {
                Some("OFF" | "REGISTRY") => {}
                Some("REGISTRY_AND_SHADOW") => {
                    return Err(invalid("MCLE does not index device shadows: use REGISTRY"))
                }
                _ => return Err(invalid("thingIndexingMode is required")),
            }
            for (key, value) in things.as_object().into_iter().flatten() {
                match key.as_str() {
                    "thingIndexingMode" | "customFields" => {}
                    "thingConnectivityIndexingMode"
                    | "deviceDefenderIndexingMode"
                    | "namedShadowIndexingMode"
                        if value == "OFF" => {}
                    _ => return Err(invalid(format!("MCLE does not support {key} = {value}"))),
                }
            }
            config["thingIndexingConfiguration"] = things.clone();
        }
        let groups = &req.body()["thingGroupIndexingConfiguration"];
        if !groups.is_null() {
            if !matches!(
                groups["thingGroupIndexingMode"].as_str(),
                Some("OFF" | "ON")
            ) {
                return Err(invalid("thingGroupIndexingMode must be OFF or ON"));
            }
            if !groups["managedFields"].is_null() {
                return Err(invalid("managedFields are set by the service"));
            }
            config["thingGroupIndexingConfiguration"] = groups.clone();
        }
        save(&self.indexing, req, "", &config)?;
        Ok(json!({}))
    }

    fn search(&self, req: &Req) -> R<Value> {
        let index = req.arg("indexName").unwrap_or_else(|| THINGS_INDEX.into());
        if req.arg("queryVersion").is_some_and(|v| v != QUERY_VERSION) {
            return Err(invalid(format!("queryVersion must be {QUERY_VERSION}")));
        }
        let text = req.required("queryString")?;
        match index.as_str() {
            THINGS_INDEX => {
                if !self.things_indexed(req) {
                    return Err(not_ready(&index));
                }
                let query = parse(&text, &thing_field)?;
                let items = all(&self.things, req)
                    .into_iter()
                    .filter(|(n, t)| thing_matches(&query, n, t))
                    .map(|(n, t)| {
                        let mut groups = Self::groups_of(&t);
                        groups.extend(self.dynamic_groups_of(req, &n, &t));
                        compact(json!({
                            "thingName": n,
                            "thingId": t["id"],
                            "thingTypeName": t["type"],
                            "thingGroupNames": groups,
                            "attributes": t["attributes"],
                        }))
                    })
                    .collect();
                page(req, "things", items, false)
            }
            GROUPS_INDEX => {
                let config = self.indexing(req);
                if config["thingGroupIndexingConfiguration"]["thingGroupIndexingMode"] != "ON" {
                    return Err(not_ready(&index));
                }
                let query = parse(&text, &group_field)?;
                let items = all(&self.groups, req)
                    .into_iter()
                    .filter_map(|(n, g)| {
                        let parents = self.ancestors(req, &n);
                        let props = &g["properties"];
                        let found = query.matches(&|field| match field {
                            "thingGroupName" => vec![n.clone()],
                            "thingGroupId" => self::text(&g["id"]),
                            "thingGroupDescription" => self::text(&props["thingGroupDescription"]),
                            "parentGroupNames" => parents.clone(),
                            other => match other.strip_prefix("attributes.") {
                                Some(a) => self::text(&props["attributePayload"]["attributes"][a]),
                                None => Vec::new(),
                            },
                        });
                        found.then(|| {
                            compact(json!({
                                "thingGroupName": n,
                                "thingGroupId": g["id"],
                                "thingGroupDescription": props["thingGroupDescription"],
                                "attributes": props["attributePayload"]["attributes"],
                                "parentGroupNames": parents,
                            }))
                        })
                    })
                    .collect();
                page(req, "thingGroups", items, false)
            }
            other => Err(crate::common::missing(format!(
                "Index {other} does not exist"
            ))),
        }
    }

    /// The query of a dynamic group; `None` for a static one.
    pub(crate) fn group_query(group: &Value) -> Option<Query> {
        let text = group["query"].as_str()?;
        // Checked when the group was written.
        parse(text, &thing_field).ok()
    }

    pub(crate) fn refuse_dynamic(group: &Value, name: &str) -> R<()> {
        if group["query"].is_null() {
            return Ok(());
        }
        Err(invalid(format!(
            "{name} is a dynamic thing group: its query decides its members"
        )))
    }

    pub(crate) fn dynamic_groups_of(&self, req: &Req, name: &str, thing: &Value) -> Vec<String> {
        all(&self.groups, req)
            .into_iter()
            .filter(|(_, g)| Self::group_query(g).is_some_and(|q| thing_matches(&q, name, thing)))
            .map(|(n, _)| n)
            .collect()
    }

    fn checked_query(&self, req: &Req, record: &mut Value) -> R<()> {
        let index = req.arg("indexName").unwrap_or_else(|| THINGS_INDEX.into());
        if index != THINGS_INDEX {
            return Err(invalid(format!("indexName must be {THINGS_INDEX}")));
        }
        if req.arg("queryVersion").is_some_and(|v| v != QUERY_VERSION) {
            return Err(invalid(format!("queryVersion must be {QUERY_VERSION}")));
        }
        if let Some(q) = req.arg("queryString") {
            parse(&q, &thing_field)?;
            record["query"] = json!(q);
        }
        Ok(())
    }

    fn create_dynamic_group(&self, req: &Req) -> R<Value> {
        let name = req.required("thingGroupName")?;
        check_name("thingGroupName", &name, 128, "")?;
        req.required("queryString")?;
        if !self.things_indexed(req) {
            return Err(invalid(
                "dynamic thing groups need thing indexing turned on",
            ));
        }
        let body = req.body();
        let properties = crate::groups::properties(
            &json!({}),
            &body["thingGroupProperties"],
            "thingGroupDescription",
        )?;
        let mut record = json!({ "properties": properties, "version": 1 });
        self.checked_query(req, &mut record)?;
        if self.groups.get(&req.ctx.sandbox, &req.key(&name)).is_some() {
            return Err(exists(format!("Thing group {name} already exists")));
        }
        let arn = req.arn(&format!("thinggroup/{name}"));
        self.set_tags(req, &arn, &body["tags"])?;
        record["id"] = json!(self.host.ids.uuid().to_string());
        record["created"] = json!(self.now());
        save(&self.groups, req, &name, &record)?;
        Ok(json!({
            "thingGroupName": name,
            "thingGroupArn": arn,
            "thingGroupId": record["id"],
            "indexName": THINGS_INDEX,
            "queryString": record["query"],
            "queryVersion": QUERY_VERSION,
        }))
    }

    fn update_dynamic_group(&self, req: &Req) -> R<Value> {
        let name = req.required("thingGroupName")?;
        let mut g = load(&self.groups, req, &name, "Thing group")?;
        if g["query"].is_null() {
            return Err(invalid(format!("{name} is not a dynamic thing group")));
        }
        expect_version(req, &g)?;
        g["properties"] = crate::groups::properties(
            &g["properties"],
            &req.body()["thingGroupProperties"],
            "thingGroupDescription",
        )?;
        self.checked_query(req, &mut g)?;
        let version = g["version"].as_i64().unwrap_or(1) + 1;
        g["version"] = json!(version);
        save(&self.groups, req, &name, &g)?;
        Ok(json!({ "version": version }))
    }

    fn delete_dynamic_group(&self, req: &Req) -> R<Value> {
        let name = req.required("thingGroupName")?;
        let Some(g) = self.groups.get(&req.ctx.sandbox, &req.key(&name)) else {
            return Ok(json!({}));
        };
        if g["query"].is_null() {
            return Err(invalid(format!("{name} is not a dynamic thing group")));
        }
        expect_version(req, &g)?;
        self.groups.delete(&req.ctx.sandbox, &req.key(&name));
        self.drop_tags(req, &req.arn(&format!("thinggroup/{name}")));
        Ok(json!({}))
    }

    pub(crate) fn fleet_op(&self, req: &Req, op: &str) -> Option<R<Value>> {
        Some(match op {
            "GetIndexingConfiguration" => Ok(self.indexing(req)),
            "UpdateIndexingConfiguration" => self.update_indexing(req),
            "SearchIndex" => self.search(req),
            "CreateDynamicThingGroup" => self.create_dynamic_group(req),
            "UpdateDynamicThingGroup" => self.update_dynamic_group(req),
            "DeleteDynamicThingGroup" => self.delete_dynamic_group(req),
            _ => return None,
        })
    }
}
