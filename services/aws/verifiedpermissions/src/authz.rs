//! `IsAuthorized`: a request's entities and context, and the decision of a store's policies.

use crate::cedar::{authorize, Entities, Entity, Request, Uid, Value as Cedar};
use crate::identity::Bearer;
use crate::stores::uid;
use crate::{invalid, text, Avp, Place};
use mcle_sdk::CloudError;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

const MAX_DEPTH: usize = 32;

fn unsupported(what: &str) -> CloudError {
    invalid(format!("MCLE does not evaluate {what}"))
}

/// An `AttributeValue`.
fn attribute(v: &Value, depth: usize) -> Result<Cedar, CloudError> {
    if depth > MAX_DEPTH {
        return Err(invalid("A value is nested too deeply"));
    }
    let Some((kind, v)) = v.as_object().and_then(|o| o.iter().next()) else {
        return Err(invalid("An attribute value needs exactly one member"));
    };
    let wrong = || invalid(format!("Invalid {kind} value"));
    Ok(match kind.as_str() {
        "boolean" => Cedar::Bool(v.as_bool().ok_or_else(wrong)?),
        "long" => Cedar::Long(v.as_i64().ok_or_else(wrong)?),
        "string" => Cedar::String(v.as_str().ok_or_else(wrong)?.into()),
        "entityIdentifier" => Cedar::Entity(uid(v)?),
        "set" => Cedar::Set(
            v.as_array()
                .ok_or_else(wrong)?
                .iter()
                .map(|x| attribute(x, depth + 1))
                .collect::<Result<_, _>>()?,
        ),
        "record" => Cedar::Record(attributes(v.as_object().ok_or_else(wrong)?, depth + 1)?),
        other => return Err(unsupported(&format!("{other} values"))),
    })
}

fn attributes(
    map: &Map<String, Value>,
    depth: usize,
) -> Result<BTreeMap<String, Cedar>, CloudError> {
    map.iter()
        .map(|(k, v)| Ok((k.clone(), attribute(v, depth)?)))
        .collect()
}

/// An entity reference of Cedar's JSON format.
fn reference(v: &Value) -> Result<Uid, CloudError> {
    let v = v.get("__entity").unwrap_or(v);
    match (v["type"].as_str(), v["id"].as_str()) {
        (Some(ty), Some(id)) => Ok(Uid {
            ty: ty.into(),
            id: id.into(),
        }),
        _ => Err(invalid("An entity reference needs a type and an id")),
    }
}

/// A value of Cedar's JSON format. With a schema, Cedar may read a plain object as an entity,
/// which MCLE does not, so one that looks like a reference is refused.
fn cedar_json(v: &Value, schema: bool, depth: usize) -> Result<Cedar, CloudError> {
    if depth > MAX_DEPTH {
        return Err(invalid("A value is nested too deeply"));
    }
    Ok(match v {
        Value::Bool(b) => Cedar::Bool(*b),
        Value::Number(n) => Cedar::Long(
            n.as_i64()
                .ok_or_else(|| invalid("Numbers must be 64-bit integers"))?,
        ),
        Value::String(s) => Cedar::String(s.clone()),
        Value::Array(a) => Cedar::Set(
            a.iter()
                .map(|x| cedar_json(x, schema, depth + 1))
                .collect::<Result<_, _>>()?,
        ),
        Value::Object(o) if o.contains_key("__entity") => Cedar::Entity(reference(v)?),
        Value::Object(o) if o.contains_key("__extn") || o.contains_key("__expr") => {
            return Err(unsupported("extension values"))
        }
        Value::Object(o) => {
            if schema && o.len() == 2 && o.contains_key("type") && o.contains_key("id") {
                return Err(unsupported(
                    "implicit entity references: write them with __entity",
                ));
            }
            Cedar::Record(
                o.iter()
                    .map(|(k, v)| Ok((k.clone(), cedar_json(v, schema, depth + 1)?)))
                    .collect::<Result<_, CloudError>>()?,
            )
        }
        Value::Null => return Err(invalid("null is not a value")),
    })
}

fn insert(out: &mut Entities, uid: Uid, entity: Entity) -> Result<(), CloudError> {
    match out.insert(uid, entity) {
        Some(_) => Err(invalid("The entities list an entity twice")),
        None => Ok(()),
    }
}

fn entities(v: &Value, schema: bool) -> Result<Entities, CloudError> {
    let mut out = Entities::new();
    if let Some(source) = v["cedarJson"].as_str() {
        let list: Vec<Value> = serde_json::from_str(source)
            .map_err(|e| invalid(format!("entities.cedarJson is not a JSON array: {e}")))?;
        for e in &list {
            if e["tags"].as_object().is_some_and(|t| !t.is_empty()) {
                return Err(unsupported("entity tags"));
            }
            let mut entity = Entity::default();
            for (k, v) in e["attrs"].as_object().into_iter().flatten() {
                entity
                    .attributes
                    .insert(k.clone(), cedar_json(v, schema, 0)?);
            }
            for p in e["parents"].as_array().into_iter().flatten() {
                entity.parents.insert(reference(p)?);
            }
            insert(&mut out, reference(&e["uid"])?, entity)?;
        }
        return Ok(out);
    }
    for e in v["entityList"].as_array().into_iter().flatten() {
        if e["tags"].as_object().is_some_and(|t| !t.is_empty()) {
            return Err(unsupported("entity tags"));
        }
        let mut entity = Entity::default();
        if let Some(map) = e["attributes"].as_object() {
            entity.attributes = attributes(map, 0)?;
        }
        for p in e["parents"].as_array().into_iter().flatten() {
            entity.parents.insert(uid(p)?);
        }
        insert(&mut out, uid(&e["identifier"])?, entity)?;
    }
    Ok(out)
}

/// `bearer` names the principal, and adds its token to the context, for requests with tokens.
fn request(b: &Value, schema: bool, bearer: Option<&Bearer>) -> Result<Request, CloudError> {
    let context = &b["context"];
    let context = if let Some(source) = context["cedarJson"].as_str() {
        match serde_json::from_str::<Value>(source) {
            Ok(v @ Value::Object(_)) => cedar_json(&v, schema, 0)?,
            _ => return Err(invalid("context.cedarJson is not a JSON object")),
        }
    } else {
        match context["contextMap"].as_object() {
            Some(map) => Cedar::Record(attributes(map, 0)?),
            None => Cedar::Record(BTreeMap::new()),
        }
    };
    let mut context = context;
    if let (Some(token), Cedar::Record(record)) =
        (bearer.and_then(|b| b.token.as_ref()), &mut context)
    {
        if record.insert("token".into(), token.clone()).is_some() {
            return Err(invalid("context.token is set from the access token"));
        }
    }
    let action = &b["action"];
    let (ty, id) = (text(&action["actionType"]), action["actionId"].as_str());
    let (false, Some(id)) = (ty.is_empty(), id) else {
        return Err(invalid("MCLE needs a principal, an action and a resource"));
    };
    Ok(Request {
        principal: match bearer {
            Some(b) => b.principal.clone(),
            None => uid(&b["principal"])?,
        },
        action: Uid {
            ty: ty.into(),
            id: id.into(),
        },
        resource: uid(&b["resource"])?,
        context,
    })
}

impl Avp {
    /// The decision of each request of `all` over one store and one set of entities.
    fn decide(
        &self,
        place: &Place,
        b: &Value,
        all: &[Value],
        bearer: Option<&Bearer>,
    ) -> Result<Vec<Value>, CloudError> {
        let (_, store) = self.store(place, &b["policyStoreId"])?;
        let schema = self.schema(&store)?;
        let mut entities = entities(&b["entities"], schema.is_some())?;
        if let Some(schema) = &schema {
            schema.add_actions(&mut entities);
        }
        if let Some(bearer) = bearer {
            bearer.add_to(&mut entities)?;
        }
        let policies = self.evaluated(place, text(&store["policyStoreId"]))?;
        all.iter()
            .map(|r| {
                let request = request(r, schema.is_some(), bearer)?;
                let (determining, allowed, errors) = authorize(&policies, &request, &entities);
                Ok(json!({
                    "decision": if allowed { "ALLOW" } else { "DENY" },
                    "determiningPolicies": determining.iter()
                        .map(|id| json!({"policyId": id})).collect::<Vec<_>>(),
                    "errors": errors.iter()
                        .map(|e| json!({"errorDescription": e})).collect::<Vec<_>>(),
                }))
            })
            .collect()
    }

    pub(crate) fn is_authorized(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let mut out = self.decide(place, b, std::slice::from_ref(b), None)?;
        out.pop().ok_or_else(|| CloudError::internal("no decision"))
    }

    pub(crate) fn batch_is_authorized(
        &self,
        place: &Place,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let all = b["requests"].as_array().cloned().unwrap_or_default();
        if all.is_empty() || all.len() > 30 {
            return Err(invalid("requests holds 1 to 30 requests"));
        }
        let same = |m: &str| all.iter().all(|r| r[m] == all[0][m]);
        if !same("principal") && !same("resource") {
            return Err(invalid(
                "Every request of a batch has the same principal or the same resource",
            ));
        }
        let results: Vec<Value> = self
            .decide(place, b, &all, None)?
            .into_iter()
            .zip(all)
            .map(|(mut result, request)| {
                result["request"] = request;
                result
            })
            .collect();
        Ok(json!({ "results": results }))
    }

    pub(crate) fn is_authorized_with_token(
        &self,
        place: &Place,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let bearer = self.bearer(place, b)?;
        let mut out = self
            .decide(place, b, std::slice::from_ref(b), Some(&bearer))?
            .pop()
            .ok_or_else(|| CloudError::internal("no decision"))?;
        out["principal"] = principal(&bearer);
        Ok(out)
    }

    pub(crate) fn batch_is_authorized_with_token(
        &self,
        place: &Place,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let all = b["requests"].as_array().cloned().unwrap_or_default();
        if all.is_empty() || all.len() > 30 {
            return Err(invalid("requests holds 1 to 30 requests"));
        }
        let bearer = self.bearer(place, b)?;
        let results: Vec<Value> = self
            .decide(place, b, &all, Some(&bearer))?
            .into_iter()
            .zip(all)
            .map(|(mut result, request)| {
                result["request"] = request;
                result
            })
            .collect();
        Ok(json!({ "principal": principal(&bearer), "results": results }))
    }
}

fn principal(bearer: &Bearer) -> Value {
    json!({"entityType": bearer.principal.ty, "entityId": bearer.principal.id})
}
