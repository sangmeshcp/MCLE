//! Things and thing types.

use crate::common::{
    all, check_name, compact, conflict, exists, invalid, load, missing, page, save, strings, Req, R,
};
use crate::Iot;
use serde_json::{json, Map, Value};

/// AWS lets a deprecated thing type be deleted five minutes later.
const DEPRECATION_WAIT: f64 = 300.0;

/// Applies an `attributePayload` to `attributes`; a replaced map, or a merged one.
pub fn apply_attributes(attributes: &Value, payload: &Value) -> R<Value> {
    if payload.is_null() {
        return Ok(attributes.clone());
    }
    let sent = match &payload["attributes"] {
        Value::Null => return Ok(attributes.clone()),
        Value::Object(o) => o,
        _ => return Err(invalid("attributePayload.attributes must be a map")),
    };
    let mut out: Map<String, Value> = if payload["merge"] == true {
        attributes.as_object().cloned().unwrap_or_default()
    } else {
        Map::new()
    };
    for (key, value) in sent {
        let value = value
            .as_str()
            .ok_or_else(|| invalid("attribute values are strings"))?;
        check_name("attribute name", key, 128, ".,@/#=[]")?;
        if value.is_empty() {
            out.remove(key);
        } else {
            out.insert(key.clone(), json!(value));
        }
    }
    if out.len() > 50 {
        return Err(invalid("a thing can have at most 50 attributes"));
    }
    Ok(Value::Object(out))
}

pub fn expect_version(req: &Req, record: &Value) -> R<()> {
    match req.number("expectedVersion")? {
        Some(v) if Some(v) != record["version"].as_i64() => Err(conflict(
            "VersionConflictException",
            "the expected version does not match",
        )),
        _ => Ok(()),
    }
}

impl Iot {
    fn thing_type(&self, req: &Req, name: &str) -> R<Value> {
        let t = load(&self.types, req, name, "Thing type")?;
        if t["deprecated"] == true {
            return Err(invalid(format!("Thing type {name} is deprecated")));
        }
        Ok(t)
    }

    pub(crate) fn thing_summary(req: &Req, name: &str, t: &Value) -> Value {
        compact(json!({
            "thingName": name,
            "thingArn": req.arn(&format!("thing/{name}")),
            "thingTypeName": t["type"],
            "attributes": t["attributes"],
            "version": t["version"],
        }))
    }

    pub(crate) fn things_op(&self, req: &Req, op: &str) -> Option<R<Value>> {
        Some(match op {
            "CreateThing" => self.create_thing(req),
            "DescribeThing" => self.describe_thing(req),
            "UpdateThing" => self.update_thing(req),
            "DeleteThing" => self.delete_thing(req),
            "ListThings" => self.list_things(req),
            "CreateThingType" => self.create_type(req),
            "DescribeThingType" => self.describe_thing_type(req),
            "ListThingTypes" => self.list_thing_types(req),
            "UpdateThingType" => self.update_type(req),
            "DeprecateThingType" => self.deprecate_type(req),
            "DeleteThingType" => self.delete_type(req),
            _ => return None,
        })
    }

    fn create_thing(&self, req: &Req) -> R<Value> {
        let name = req.required("thingName")?;
        check_name("thingName", &name, 128, "")?;
        let body = req.body();
        let thing_type = body["thingTypeName"].as_str();
        if let Some(t) = thing_type {
            self.thing_type(req, t)?;
        }
        let billing = body["billingGroupName"].as_str();
        if let Some(b) = billing {
            load(&self.billing, req, b, "Billing group")?;
        }
        let attributes = apply_attributes(&json!({}), &body["attributePayload"])?;
        let arn = req.arn(&format!("thing/{name}"));
        if let Some(old) = self.things.get(&req.ctx.sandbox, &req.key(&name)) {
            // The same request again is answered as the first was.
            if old["type"] == json!(thing_type) && old["attributes"] == attributes {
                return Ok(json!({ "thingName": name, "thingArn": arn, "thingId": old["id"] }));
            }
            return Err(exists(format!(
                "Thing {name} already exists with different properties"
            )));
        }
        let thing = json!({
            "id": self.host.ids.uuid().to_string(),
            "type": thing_type,
            "billing": billing,
            "attributes": attributes,
            "version": 1,
            "groups": [],
            "principals": {},
        });
        save(&self.things, req, &name, &thing)?;
        Ok(json!({ "thingName": name, "thingArn": arn, "thingId": thing["id"] }))
    }

    fn describe_thing(&self, req: &Req) -> R<Value> {
        let name = req.required("thingName")?;
        let t = load(&self.things, req, &name, "Thing")?;
        let mut out = Self::thing_summary(req, &name, &t);
        out["thingId"] = t["id"].clone();
        out["defaultClientId"] = json!(name);
        if !t["billing"].is_null() {
            out["billingGroupName"] = t["billing"].clone();
        }
        Ok(out)
    }

    fn update_thing(&self, req: &Req) -> R<Value> {
        let name = req.required("thingName")?;
        let mut t = load(&self.things, req, &name, "Thing")?;
        expect_version(req, &t)?;
        let body = req.body();
        t["attributes"] = apply_attributes(&t["attributes"], &body["attributePayload"])?;
        if body["removeThingType"] == true {
            t["type"] = Value::Null;
        } else if let Some(new) = body["thingTypeName"].as_str() {
            self.thing_type(req, new)?;
            t["type"] = json!(new);
        }
        t["version"] = json!(t["version"].as_i64().unwrap_or(1) + 1);
        save(&self.things, req, &name, &t)?;
        Ok(json!({}))
    }

    fn delete_thing(&self, req: &Req) -> R<Value> {
        let name = req.required("thingName")?;
        // Deleting a thing that is not there succeeds.
        let Some(t) = self.things.get(&req.ctx.sandbox, &req.key(&name)) else {
            return Ok(json!({}));
        };
        expect_version(req, &t)?;
        if t["principals"].as_object().is_some_and(|p| !p.is_empty()) {
            return Err(invalid(format!(
                "Cannot delete {name} while principals are attached to it"
            )));
        }
        self.things.delete(&req.ctx.sandbox, &req.key(&name));
        Ok(json!({}))
    }

    fn list_things(&self, req: &Req) -> R<Value> {
        let (attribute, value) = (req.arg("attributeName"), req.arg("attributeValue"));
        let prefix = req.flag("usePrefixAttributeValue");
        let thing_type = req.arg("thingTypeName");
        let items = all(&self.things, req)
            .into_iter()
            .filter(|(_, t)| {
                thing_type
                    .as_deref()
                    .is_none_or(|w| t["type"].as_str() == Some(w))
            })
            .filter(|(_, t)| {
                let Some(a) = attribute.as_deref() else {
                    return true;
                };
                match (t["attributes"][a].as_str(), value.as_deref()) {
                    (Some(have), Some(want)) if prefix => have.starts_with(want),
                    (Some(have), Some(want)) => have == want,
                    (have, None) => have.is_some(),
                    (None, _) => false,
                }
            })
            .map(|(name, t)| Self::thing_summary(req, &name, &t))
            .collect();
        page(req, "things", items, false)
    }

    fn create_type(&self, req: &Req) -> R<Value> {
        let name = req.required("thingTypeName")?;
        check_name("thingTypeName", &name, 128, "")?;
        let properties = type_properties(&req.body()["thingTypeProperties"])?;
        if self.types.get(&req.ctx.sandbox, &req.key(&name)).is_some() {
            return Err(exists(format!("Thing type {name} already exists")));
        }
        let arn = req.arn(&format!("thingtype/{name}"));
        let id = self.host.ids.uuid().to_string();
        self.set_tags(req, &arn, &req.body()["tags"])?;
        let record = json!({
            "id": id, "properties": properties, "created": self.now(), "deprecated": false,
        });
        save(&self.types, req, &name, &record)?;
        Ok(json!({ "thingTypeName": name, "thingTypeArn": arn, "thingTypeId": id }))
    }

    fn type_view(req: &Req, name: &str, t: &Value) -> Value {
        json!({
            "thingTypeName": name,
            "thingTypeArn": req.arn(&format!("thingtype/{name}")),
            "thingTypeProperties": t["properties"],
            "thingTypeMetadata": compact(json!({
                "deprecated": t["deprecated"],
                "deprecationDate": t["deprecatedAt"],
                "creationDate": t["created"],
            })),
        })
    }

    fn describe_thing_type(&self, req: &Req) -> R<Value> {
        let name = req.required("thingTypeName")?;
        let t = load(&self.types, req, &name, "Thing type")?;
        let mut out = Self::type_view(req, &name, &t);
        out["thingTypeId"] = t["id"].clone();
        Ok(out)
    }

    fn list_thing_types(&self, req: &Req) -> R<Value> {
        let wanted = req.arg("thingTypeName");
        let items = all(&self.types, req)
            .into_iter()
            .filter(|(n, _)| wanted.as_deref().is_none_or(|w| w == n))
            .map(|(n, t)| Self::type_view(req, &n, &t))
            .collect();
        page(req, "thingTypes", items, false)
    }

    fn update_type(&self, req: &Req) -> R<Value> {
        let name = req.required("thingTypeName")?;
        let mut t = load(&self.types, req, &name, "Thing type")?;
        if t["deprecated"] == true {
            return Err(invalid(format!("Thing type {name} is deprecated")));
        }
        let sent = type_properties(&req.body()["thingTypeProperties"])?;
        for (k, v) in sent.as_object().into_iter().flatten() {
            if k == "searchableAttributes" {
                return Err(invalid("searchableAttributes cannot be changed"));
            }
            t["properties"][k] = v.clone();
        }
        save(&self.types, req, &name, &t)?;
        Ok(json!({}))
    }

    fn deprecate_type(&self, req: &Req) -> R<Value> {
        let name = req.required("thingTypeName")?;
        let mut t = load(&self.types, req, &name, "Thing type")?;
        if req.body()["undoDeprecate"] == true {
            t["deprecated"] = json!(false);
            t["deprecatedAt"] = Value::Null;
        } else if t["deprecated"] != true {
            t["deprecated"] = json!(true);
            t["deprecatedAt"] = json!(self.now());
        }
        save(&self.types, req, &name, &t)?;
        Ok(json!({}))
    }

    fn delete_type(&self, req: &Req) -> R<Value> {
        let name = req.required("thingTypeName")?;
        let t = load(&self.types, req, &name, "Thing type")?;
        if t["deprecated"] != true {
            return Err(invalid(format!("Thing type {name} is not deprecated")));
        }
        if self.now() - t["deprecatedAt"].as_f64().unwrap_or_default() < DEPRECATION_WAIT {
            return Err(invalid(format!(
                "Please wait for 5 minutes after deprecation and then retry: {name}"
            )));
        }
        if all(&self.things, req)
            .iter()
            .any(|(_, thing)| thing["type"].as_str() == Some(name.as_str()))
        {
            return Err(invalid(format!(
                "Thing type {name} is still used by a thing"
            )));
        }
        self.types.delete(&req.ctx.sandbox, &req.key(&name));
        self.drop_tags(req, &req.arn(&format!("thingtype/{name}")));
        Ok(json!({}))
    }

    /// The thing a request names by `thingName` or `thingArn`.
    pub(crate) fn named_thing(&self, req: &Req) -> R<(String, Value)> {
        let name = match req.arg("thingName") {
            Some(n) => n,
            None => {
                let arn = req.required("thingArn")?;
                arn.strip_prefix(&req.arn("thing/"))
                    .ok_or_else(|| missing(format!("Thing {arn} does not exist")))?
                    .to_string()
            }
        };
        let t = load(&self.things, req, &name, "Thing")?;
        Ok((name, t))
    }

    pub(crate) fn groups_of(thing: &Value) -> Vec<String> {
        strings(&thing["groups"])
    }
}

fn type_properties(p: &Value) -> R<Value> {
    let mut out = Map::new();
    for (key, value) in p.as_object().into_iter().flatten() {
        match key.as_str() {
            "thingTypeDescription" | "searchableAttributes" => {
                out.insert(key.clone(), value.clone());
            }
            _ => return Err(invalid(format!("MCLE does not support {key}"))),
        }
    }
    if out
        .get("searchableAttributes")
        .and_then(Value::as_array)
        .is_some_and(|a| a.len() > 3)
    {
        return Err(invalid("at most 3 searchable attributes"));
    }
    Ok(Value::Object(out))
}
