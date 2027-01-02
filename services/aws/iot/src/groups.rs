//! Thing groups and billing groups.

use crate::common::{all, check_name, compact, exists, invalid, load, page, save, strings, Req, R};
use crate::things::{apply_attributes, expect_version};
use crate::Iot;
use serde_json::{json, Value};

const MAX_DEPTH: usize = 7;

/// The members a group's properties can have.
pub fn properties(current: &Value, sent: &Value, description: &str) -> R<Value> {
    let mut out = current.clone();
    if !out.is_object() {
        out = json!({});
    }
    for (key, _) in sent.as_object().into_iter().flatten() {
        if key != description && key != "attributePayload" {
            return Err(invalid(format!("unknown property {key}")));
        }
    }
    if let Some(d) = sent[description].as_str() {
        out[description] = json!(d);
    }
    if !sent["attributePayload"].is_null() {
        let now = apply_attributes(
            &out["attributePayload"]["attributes"],
            &sent["attributePayload"],
        )?;
        out["attributePayload"] = json!({ "attributes": now });
    }
    Ok(out)
}

impl Iot {
    pub(crate) fn groups_op(&self, req: &Req, op: &str) -> Option<R<Value>> {
        Some(match op {
            "CreateThingGroup" => self.create_group(req),
            "DescribeThingGroup" => self.describe_group(req),
            "UpdateThingGroup" => self.update_group(req),
            "DeleteThingGroup" => self.delete_group(req),
            "ListThingGroups" => self.list_groups(req),
            "AddThingToThingGroup" => self.membership(req, true),
            "RemoveThingFromThingGroup" => self.membership(req, false),
            "UpdateThingGroupsForThing" => self.update_memberships(req),
            "ListThingGroupsForThing" => self.groups_for_thing(req),
            "ListThingsInThingGroup" => self.things_in_group(req),
            "CreateBillingGroup" => self.create_billing(req),
            "DescribeBillingGroup" => self.describe_billing(req),
            "UpdateBillingGroup" => self.update_billing(req),
            "DeleteBillingGroup" => self.delete_billing(req),
            "ListBillingGroups" => self.list_billing(req),
            "AddThingToBillingGroup" => self.bill(req, true),
            "RemoveThingFromBillingGroup" => self.bill(req, false),
            "ListThingsInBillingGroup" => self.things_in_billing(req),
            _ => return None,
        })
    }

    /// The groups from the root down to `name`'s parent.
    pub(crate) fn ancestors(&self, req: &Req, name: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut at = name.to_string();
        while let Some(parent) = self
            .groups
            .get(&req.ctx.sandbox, &req.key(&at))
            .and_then(|g| g["parent"].as_str().map(str::to_string))
        {
            if out.len() > MAX_DEPTH {
                break;
            }
            out.push(parent.clone());
            at = parent;
        }
        out.reverse();
        out
    }

    fn group_ref(req: &Req, name: &str) -> Value {
        json!({ "groupName": name, "groupArn": req.arn(&format!("thinggroup/{name}")) })
    }

    fn create_group(&self, req: &Req) -> R<Value> {
        let name = req.required("thingGroupName")?;
        check_name("thingGroupName", &name, 128, "")?;
        let body = req.body();
        let parent = body["parentGroupName"].as_str();
        if let Some(p) = parent {
            let up = load(&self.groups, req, p, "Thing group")?;
            Self::refuse_dynamic(&up, p)?;
            if self.ancestors(req, p).len() + 1 >= MAX_DEPTH {
                return Err(invalid("thing groups nest at most 7 deep"));
            }
        }
        let props = properties(
            &json!({}),
            &body["thingGroupProperties"],
            "thingGroupDescription",
        )?;
        let arn = req.arn(&format!("thinggroup/{name}"));
        if let Some(old) = self.groups.get(&req.ctx.sandbox, &req.key(&name)) {
            if old["query"].is_null()
                && old["parent"] == json!(parent)
                && old["properties"] == props
            {
                return Ok(json!({ "thingGroupName": name, "thingGroupArn": arn,
                                  "thingGroupId": old["id"] }));
            }
            return Err(exists(format!("Thing group {name} already exists")));
        }
        let id = self.host.ids.uuid().to_string();
        self.set_tags(req, &arn, &body["tags"])?;
        let record = json!({
            "id": id, "parent": parent, "properties": props, "version": 1, "created": self.now(),
        });
        save(&self.groups, req, &name, &record)?;
        Ok(json!({ "thingGroupName": name, "thingGroupArn": arn, "thingGroupId": id }))
    }

    fn describe_group(&self, req: &Req) -> R<Value> {
        let name = req.required("thingGroupName")?;
        let g = load(&self.groups, req, &name, "Thing group")?;
        let chain: Vec<Value> = self
            .ancestors(req, &name)
            .iter()
            .map(|n| Self::group_ref(req, n))
            .collect();
        let mut metadata = json!({ "creationDate": g["created"] });
        if let Some(p) = g["parent"].as_str() {
            metadata["parentGroupName"] = json!(p);
            metadata["rootToParentThingGroups"] = json!(chain);
        }
        let mut out = json!({
            "thingGroupName": name,
            "thingGroupId": g["id"],
            "thingGroupArn": req.arn(&format!("thinggroup/{name}")),
            "version": g["version"],
            "thingGroupProperties": g["properties"],
            "thingGroupMetadata": metadata,
        });
        if !g["query"].is_null() {
            out["queryString"] = g["query"].clone();
            out["indexName"] = json!("AWS_Things");
            out["queryVersion"] = json!("2017-09-30");
            out["status"] = json!("ACTIVE");
        }
        Ok(out)
    }

    fn update_group(&self, req: &Req) -> R<Value> {
        let name = req.required("thingGroupName")?;
        let mut g = load(&self.groups, req, &name, "Thing group")?;
        Self::refuse_dynamic(&g, &name)?;
        expect_version(req, &g)?;
        g["properties"] = properties(
            &g["properties"],
            &req.body()["thingGroupProperties"],
            "thingGroupDescription",
        )?;
        let version = g["version"].as_i64().unwrap_or(1) + 1;
        g["version"] = json!(version);
        save(&self.groups, req, &name, &g)?;
        Ok(json!({ "version": version }))
    }

    fn delete_group(&self, req: &Req) -> R<Value> {
        let name = req.required("thingGroupName")?;
        let Some(g) = self.groups.get(&req.ctx.sandbox, &req.key(&name)) else {
            return Ok(json!({}));
        };
        Self::refuse_dynamic(&g, &name)?;
        expect_version(req, &g)?;
        if all(&self.groups, req)
            .iter()
            .any(|(_, c)| c["parent"].as_str() == Some(name.as_str()))
        {
            return Err(invalid(format!(
                "Cannot delete {name} while it has child groups"
            )));
        }
        for (thing, mut record) in all(&self.things, req) {
            let mut groups = Self::groups_of(&record);
            if groups.contains(&name) {
                groups.retain(|n| n != &name);
                record["groups"] = json!(groups);
                save(&self.things, req, &thing, &record)?;
            }
        }
        self.groups.delete(&req.ctx.sandbox, &req.key(&name));
        self.drop_tags(req, &req.arn(&format!("thinggroup/{name}")));
        Ok(json!({}))
    }

    fn list_groups(&self, req: &Req) -> R<Value> {
        let parent = req.arg("parentGroup");
        let prefix = req.arg("namePrefixFilter").unwrap_or_default();
        let recursive = req.input.query("recursive") != Some("false");
        if let Some(p) = &parent {
            load(&self.groups, req, p, "Thing group")?;
        }
        let items = all(&self.groups, req)
            .into_iter()
            .filter(|(n, _)| n.starts_with(&prefix))
            .filter(|(n, g)| match &parent {
                Some(p) if recursive => self.ancestors(req, n).contains(p),
                Some(p) => g["parent"].as_str() == Some(p.as_str()),
                None => recursive || g["parent"].is_null(),
            })
            .map(|(n, _)| Self::group_ref(req, &n))
            .collect();
        page(req, "thingGroups", items, false)
    }

    /// The group a request names by `thingGroupName` or `thingGroupArn`.
    fn named_group(&self, req: &Req) -> R<String> {
        let name = req.arg("thingGroupName").or_else(|| {
            let arn = req.arg("thingGroupArn")?;
            arn.strip_prefix(&req.arn("thinggroup/"))
                .map(str::to_string)
        });
        let name = name.ok_or_else(|| invalid("thingGroupName is required"))?;
        load(&self.groups, req, &name, "Thing group")?;
        Ok(name)
    }

    fn join(&self, req: &Req, thing: &str, add: &[String], remove: &[String]) -> R<()> {
        let mut record = load(&self.things, req, thing, "Thing")?;
        let mut groups = Self::groups_of(&record);
        groups.retain(|g| !remove.contains(g));
        for g in add {
            let group = load(&self.groups, req, g, "Thing group")?;
            Self::refuse_dynamic(&group, g)?;
            if !groups.contains(g) {
                groups.push(g.clone());
            }
        }
        if groups.len() > 10 {
            return Err(invalid("a thing can be in at most 10 groups"));
        }
        record["groups"] = json!(groups);
        save(&self.things, req, thing, &record)
    }

    fn membership(&self, req: &Req, add: bool) -> R<Value> {
        let group = [self.named_group(req)?];
        let (thing, _) = self.named_thing(req)?;
        if add {
            self.join(req, &thing, &group, &[])?;
        } else {
            self.join(req, &thing, &[], &group)?;
        }
        Ok(json!({}))
    }

    fn update_memberships(&self, req: &Req) -> R<Value> {
        let (thing, _) = self.named_thing(req)?;
        let add = strings(&req.body()["thingGroupsToAdd"]);
        let remove = strings(&req.body()["thingGroupsToRemove"]);
        self.join(req, &thing, &add, &remove)?;
        Ok(json!({}))
    }

    fn groups_for_thing(&self, req: &Req) -> R<Value> {
        let (name, t) = self.named_thing(req)?;
        let mut groups = Self::groups_of(&t);
        groups.extend(self.dynamic_groups_of(req, &name, &t));
        let items = groups.iter().map(|g| Self::group_ref(req, g)).collect();
        page(req, "thingGroups", items, false)
    }

    /// The things of `group`, and of the groups below it when `recursive`.
    pub(crate) fn members(&self, req: &Req, group: &str, recursive: bool) -> Vec<String> {
        let dynamic = self
            .groups
            .get(&req.ctx.sandbox, &req.key(group))
            .and_then(|g| Self::group_query(&g));
        all(&self.things, req)
            .into_iter()
            .filter(|(name, t)| {
                if let Some(query) = &dynamic {
                    return crate::fleet::thing_matches(query, name, t);
                }
                Self::groups_of(t).iter().any(|g| {
                    g == group || (recursive && self.ancestors(req, g).iter().any(|a| a == group))
                })
            })
            .map(|(n, _)| n)
            .collect()
    }

    fn things_in_group(&self, req: &Req) -> R<Value> {
        let group = self.named_group(req)?;
        let items = self
            .members(req, &group, req.flag("recursive"))
            .into_iter()
            .map(Value::String)
            .collect();
        page(req, "things", items, false)
    }

    fn create_billing(&self, req: &Req) -> R<Value> {
        let name = req.required("billingGroupName")?;
        check_name("billingGroupName", &name, 128, "")?;
        let props = properties(
            &json!({}),
            &req.body()["billingGroupProperties"],
            "billingGroupDescription",
        )?;
        let arn = req.arn(&format!("billinggroup/{name}"));
        if self
            .billing
            .get(&req.ctx.sandbox, &req.key(&name))
            .is_some()
        {
            return Err(exists(format!("Billing group {name} already exists")));
        }
        let id = self.host.ids.uuid().to_string();
        self.set_tags(req, &arn, &req.body()["tags"])?;
        let record = json!({ "id": id, "properties": props, "version": 1, "created": self.now() });
        save(&self.billing, req, &name, &record)?;
        Ok(json!({ "billingGroupName": name, "billingGroupArn": arn, "billingGroupId": id }))
    }

    fn describe_billing(&self, req: &Req) -> R<Value> {
        let name = req.required("billingGroupName")?;
        let g = load(&self.billing, req, &name, "Billing group")?;
        Ok(compact(json!({
            "billingGroupName": name,
            "billingGroupId": g["id"],
            "billingGroupArn": req.arn(&format!("billinggroup/{name}")),
            "version": g["version"],
            "billingGroupProperties": g["properties"],
            "billingGroupMetadata": { "creationDate": g["created"] },
        })))
    }

    fn update_billing(&self, req: &Req) -> R<Value> {
        let name = req.required("billingGroupName")?;
        let mut g = load(&self.billing, req, &name, "Billing group")?;
        expect_version(req, &g)?;
        g["properties"] = properties(
            &g["properties"],
            &req.body()["billingGroupProperties"],
            "billingGroupDescription",
        )?;
        let version = g["version"].as_i64().unwrap_or(1) + 1;
        g["version"] = json!(version);
        save(&self.billing, req, &name, &g)?;
        Ok(json!({ "version": version }))
    }

    fn billed(&self, req: &Req, group: &str) -> Vec<String> {
        all(&self.things, req)
            .into_iter()
            .filter(|(_, t)| t["billing"].as_str() == Some(group))
            .map(|(n, _)| n)
            .collect()
    }

    fn delete_billing(&self, req: &Req) -> R<Value> {
        let name = req.required("billingGroupName")?;
        let Some(g) = self.billing.get(&req.ctx.sandbox, &req.key(&name)) else {
            return Ok(json!({}));
        };
        expect_version(req, &g)?;
        if !self.billed(req, &name).is_empty() {
            return Err(invalid(format!("Billing group {name} still has things")));
        }
        self.billing.delete(&req.ctx.sandbox, &req.key(&name));
        self.drop_tags(req, &req.arn(&format!("billinggroup/{name}")));
        Ok(json!({}))
    }

    fn list_billing(&self, req: &Req) -> R<Value> {
        let prefix = req.arg("namePrefixFilter").unwrap_or_default();
        let items = all(&self.billing, req)
            .into_iter()
            .filter(|(n, _)| n.starts_with(&prefix))
            .map(|(n, _)| {
                json!({ "groupName": n, "groupArn": req.arn(&format!("billinggroup/{n}")) })
            })
            .collect();
        page(req, "billingGroups", items, false)
    }

    fn named_billing(&self, req: &Req) -> R<String> {
        let name = req.arg("billingGroupName").or_else(|| {
            let arn = req.arg("billingGroupArn")?;
            arn.strip_prefix(&req.arn("billinggroup/"))
                .map(str::to_string)
        });
        let name = name.ok_or_else(|| invalid("billingGroupName is required"))?;
        load(&self.billing, req, &name, "Billing group")?;
        Ok(name)
    }

    fn bill(&self, req: &Req, add: bool) -> R<Value> {
        let group = self.named_billing(req)?;
        let (thing, mut record) = self.named_thing(req)?;
        let current = record["billing"].as_str().map(str::to_string);
        if add {
            if current.as_deref().is_some_and(|c| c != group) {
                return Err(invalid("the thing is already in another billing group"));
            }
            record["billing"] = json!(group);
        } else if current.as_deref() == Some(group.as_str()) {
            record["billing"] = Value::Null;
        }
        save(&self.things, req, &thing, &record)?;
        Ok(json!({}))
    }

    fn things_in_billing(&self, req: &Req) -> R<Value> {
        let group = self.named_billing(req)?;
        let items = self
            .billed(req, &group)
            .into_iter()
            .map(Value::String)
            .collect();
        page(req, "things", items, false)
    }
}
