use crate::{error, parent, str_of, Logs};
use mcle_cloud_aws::authz::conditions_match;
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const SOURCE: &str = "delivery_source";
const DESTINATION: &str = "delivery_destination";
const DELIVERY: &str = "delivery";

fn not_found(what: &str) -> CloudError {
    error(
        ErrorKind::NotFound,
        "ResourceNotFoundException",
        format!("{what} not found"),
    )
}

fn arn(ctx: &RequestContext, kind: &str, name: &str) -> String {
    let p = parent(ctx);
    let (account, region) = p.split_once('/').unwrap_or(("000000000000", "us-east-1"));
    format!("arn:aws:logs:{region}:{account}:{kind}:{name}")
}

/// `CWL`, `S3`, `FH` or `XRAY`, from the destination resource's ARN.
fn destination_type(resource: &str) -> &'static str {
    match resource.split(':').nth(2) {
        Some("s3") => "S3",
        Some("firehose") => "FH",
        Some("xray") => "XRAY",
        _ => "CWL",
    }
}

fn one_or_many(v: &Value) -> Vec<&Value> {
    match v {
        Value::Array(a) => a.iter().collect(),
        Value::Null => Vec::new(),
        v => vec![v],
    }
}

/// Whether a destination policy lets `account` call CreateDelivery: a matching Allow and no matching Deny.
fn policy_allows(policy: &str, account: &str, region: &str) -> bool {
    let Ok(doc) = serde_json::from_str::<Value>(policy) else {
        return false;
    };
    let principal_matches = |p: &Value| {
        let names = match p {
            Value::Object(o) => o.get("AWS").map(one_or_many).unwrap_or_default(),
            p => vec![p],
        };
        names
            .iter()
            .filter_map(|n| n.as_str())
            .any(|n| n == "*" || n == account || n.split(':').nth(4) == Some(account))
    };
    let action_matches = |a: &Value| {
        one_or_many(a).iter().filter_map(|a| a.as_str()).any(|a| {
            a == "*"
                || a.eq_ignore_ascii_case("logs:*")
                || a.eq_ignore_ascii_case("logs:CreateDelivery")
        })
    };
    let context = BTreeMap::from([
        ("aws:PrincipalAccount".into(), account.into()),
        ("aws:RequestedRegion".into(), region.into()),
    ]);
    let mut allowed = false;
    for st in one_or_many(&doc["Statement"]) {
        if st
            .get("Condition")
            .is_some_and(|c| !conditions_match(c, &context))
            || !principal_matches(&st["Principal"])
            || !action_matches(&st["Action"])
        {
            continue;
        }
        match st["Effect"].as_str() {
            Some("Deny") => return false,
            Some("Allow") => allowed = true,
            _ => {}
        }
    }
    allowed
}

fn tags(b: &Value) -> Value {
    b.get("tags")
        .filter(|t| t.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}))
}

/// Records are returned without their internal members.
fn view(rec: &CrudRecord) -> Value {
    let mut v = rec.body.clone();
    if let Some(o) = v.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    v
}

impl Logs {
    fn delivery_key(ctx: &RequestContext, name: &str) -> String {
        format!("{}/{name}", parent(ctx))
    }

    fn delivery_find(&self, ctx: &RequestContext, ty: &str, name: &str) -> Option<CrudRecord> {
        self.engine
            .get(&ctx.sandbox, ty, &Self::delivery_key(ctx, name))
    }

    fn upsert(
        &self,
        ctx: &RequestContext,
        ty: &str,
        name: &str,
        body: Value,
    ) -> Result<Value, CloudError> {
        let rec = match self.delivery_find(ctx, ty, name) {
            Some(rec) => self.engine.replace(&ctx.sandbox, rec, body)?,
            None => {
                let t = CrudTarget {
                    id: Self::delivery_key(ctx, name),
                    name: name.into(),
                    parent: parent(ctx),
                };
                self.engine
                    .create(&ctx.sandbox, ty, &t, body)?
                    .ok_or_else(|| error(ErrorKind::Conflict, "ConflictException", "exists"))?
            }
        };
        Ok(view(&rec))
    }

    fn by_arn(&self, ctx: &RequestContext, resource: &str) -> Option<CrudRecord> {
        [SOURCE, DESTINATION, DELIVERY].iter().find_map(|ty| {
            self.engine
                .list(&ctx.sandbox, ty, &parent(ctx))
                .into_iter()
                .find(|r| r.body["arn"] == resource)
        })
    }

    pub(crate) fn is_delivery_arn(resource: &str) -> bool {
        resource.contains(":delivery-source:")
            || resource.contains(":delivery-destination:")
            || resource.contains(":delivery:")
    }

    /// Tagging on delivery sources, destinations and deliveries.
    pub(crate) fn delivery_tags(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let rec = self
            .by_arn(ctx, str_of(b, "resourceArn"))
            .ok_or_else(|| not_found("Resource"))?;
        let mut current = rec.body["tags"].as_object().cloned().unwrap_or_default();
        match op {
            "TagResource" => {
                for (k, v) in b["tags"].as_object().into_iter().flatten() {
                    current.insert(k.clone(), v.clone());
                }
            }
            "UntagResource" => {
                for k in b["tagKeys"].as_array().into_iter().flatten() {
                    if let Some(k) = k.as_str() {
                        current.remove(k);
                    }
                }
            }
            _ => return Ok(json!({ "tags": current })),
        }
        let mut body = rec.body.clone();
        body["tags"] = Value::Object(current);
        self.engine.replace(&ctx.sandbox, rec, body)?;
        Ok(json!({}))
    }

    fn describe_all(&self, ctx: &RequestContext, ty: &str, field: &str) -> Value {
        let mut recs = self.engine.list(&ctx.sandbox, ty, &parent(ctx));
        recs.sort_by(|a, b| a.name.cmp(&b.name));
        json!({ field: recs.iter().map(view).collect::<Vec<_>>() })
    }

    pub(crate) fn delivery(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let name = str_of(b, "name");
        match op {
            "PutDeliverySource" => {
                let resource = str_of(b, "resourceArn");
                let service = resource.split(':').nth(2).unwrap_or_default();
                let existing = self.delivery_find(ctx, SOURCE, name);
                let body = json!({
                    "name": name, "arn": arn(ctx, "delivery-source", name),
                    "resourceArns": [resource], "service": service, "logType": b["logType"],
                    "tags": existing.map(|r| r.body["tags"].clone()).unwrap_or_else(|| tags(b)),
                });
                Ok(json!({ "deliverySource": self.upsert(ctx, SOURCE, name, body)? }))
            }
            "GetDeliverySource" => {
                let rec = self
                    .delivery_find(ctx, SOURCE, name)
                    .ok_or_else(|| not_found("Delivery source"))?;
                Ok(json!({ "deliverySource": view(&rec) }))
            }
            "DescribeDeliverySources" => Ok(self.describe_all(ctx, SOURCE, "deliverySources")),
            "DeleteDeliverySource" => self.delete_named(ctx, SOURCE, name, "deliverySourceName"),
            "PutDeliveryDestination" => {
                let config = b["deliveryDestinationConfiguration"].clone();
                let resource = str_of(&config, "destinationResourceArn");
                let existing = self.delivery_find(ctx, DESTINATION, name);
                let mut body = json!({
                    "name": name, "arn": arn(ctx, "delivery-destination", name),
                    "deliveryDestinationType": destination_type(resource),
                    "deliveryDestinationConfiguration": config,
                    "tags": existing.as_ref().map(|r| r.body["tags"].clone()).unwrap_or_else(|| tags(b)),
                });
                if let Some(f) = b.get("outputFormat").filter(|v| !v.is_null()) {
                    body["outputFormat"] = f.clone();
                }
                if let Some(p) = existing
                    .as_ref()
                    .map(|r| r.body["_policy"].clone())
                    .filter(|p| !p.is_null())
                {
                    body["_policy"] = p;
                }
                Ok(json!({ "deliveryDestination": self.upsert(ctx, DESTINATION, name, body)? }))
            }
            "GetDeliveryDestination" => {
                let rec = self
                    .delivery_find(ctx, DESTINATION, name)
                    .ok_or_else(|| not_found("Delivery destination"))?;
                Ok(json!({ "deliveryDestination": view(&rec) }))
            }
            "DescribeDeliveryDestinations" => {
                Ok(self.describe_all(ctx, DESTINATION, "deliveryDestinations"))
            }
            "DeleteDeliveryDestination" => {
                self.delete_named(ctx, DESTINATION, name, "deliveryDestinationArn")
            }
            "PutDeliveryDestinationPolicy"
            | "GetDeliveryDestinationPolicy"
            | "DeleteDeliveryDestinationPolicy" => {
                let dname = str_of(b, "deliveryDestinationName");
                let rec = self
                    .delivery_find(ctx, DESTINATION, dname)
                    .ok_or_else(|| not_found("Delivery destination"))?;
                let mut body = rec.body.clone();
                match op {
                    "PutDeliveryDestinationPolicy" => {
                        body["_policy"] = b["deliveryDestinationPolicy"].clone();
                        self.engine.replace(&ctx.sandbox, rec, body)?;
                        Ok(
                            json!({ "policy": { "deliveryDestinationPolicy": b["deliveryDestinationPolicy"] } }),
                        )
                    }
                    "GetDeliveryDestinationPolicy" => {
                        let p = &rec.body["_policy"];
                        Ok(if p.is_null() {
                            json!({})
                        } else {
                            json!({ "policy": { "deliveryDestinationPolicy": p } })
                        })
                    }
                    _ => {
                        if let Some(o) = body.as_object_mut() {
                            o.remove("_policy");
                        }
                        self.engine.replace(&ctx.sandbox, rec, body)?;
                        Ok(json!({}))
                    }
                }
            }
            "CreateDelivery" => {
                let source = str_of(b, "deliverySourceName");
                let dest_arn = str_of(b, "deliveryDestinationArn");
                self.delivery_find(ctx, SOURCE, source)
                    .ok_or_else(|| not_found("Delivery source"))?;
                let mut parts = dest_arn.splitn(6, ':').skip(3);
                let owner = match (parts.next(), parts.next()) {
                    (Some(region), Some(account)) => format!("{account}/{region}"),
                    _ => parent(ctx),
                };
                let dest = self
                    .engine
                    .list(&ctx.sandbox, DESTINATION, &owner)
                    .into_iter()
                    .find(|r| r.body["arn"] == dest_arn)
                    .ok_or_else(|| not_found("Delivery destination"))?;
                if owner != parent(ctx) {
                    let caller = parent(ctx);
                    let (account, region) = caller.split_once('/').unwrap_or_default();
                    let policy = dest.body["_policy"].as_str().unwrap_or_default();
                    if !policy_allows(policy, account, region) {
                        return Err(error(
                            ErrorKind::AccessDenied,
                            "AccessDeniedException",
                            "The delivery destination policy does not allow this account.",
                        ));
                    }
                }
                let duplicate = self
                    .engine
                    .list(&ctx.sandbox, DELIVERY, &parent(ctx))
                    .iter()
                    .any(|r| {
                        r.body["deliverySourceName"] == source
                            && r.body["deliveryDestinationArn"] == dest_arn
                    });
                if duplicate {
                    return Err(error(
                        ErrorKind::Conflict,
                        "ConflictException",
                        "A delivery already exists for this source and destination.",
                    ));
                }
                let id = self.host.ids.alnum(16);
                let mut body = json!({
                    "id": id, "arn": arn(ctx, "delivery", &id),
                    "deliverySourceName": source, "deliveryDestinationArn": dest_arn,
                    "deliveryDestinationType": dest.body["deliveryDestinationType"],
                    "tags": tags(b),
                });
                for k in ["recordFields", "fieldDelimiter", "s3DeliveryConfiguration"] {
                    if let Some(v) = b.get(k).filter(|v| !v.is_null()) {
                        body[k] = v.clone();
                    }
                }
                Ok(json!({ "delivery": self.upsert(ctx, DELIVERY, &id, body)? }))
            }
            "GetDelivery" => {
                let rec = self
                    .delivery_find(ctx, DELIVERY, str_of(b, "id"))
                    .ok_or_else(|| not_found("Delivery"))?;
                Ok(json!({ "delivery": view(&rec) }))
            }
            "DescribeDeliveries" => Ok(self.describe_all(ctx, DELIVERY, "deliveries")),
            "UpdateDeliveryConfiguration" => {
                let rec = self
                    .delivery_find(ctx, DELIVERY, str_of(b, "id"))
                    .ok_or_else(|| not_found("Delivery"))?;
                let mut body = rec.body.clone();
                for k in ["recordFields", "fieldDelimiter", "s3DeliveryConfiguration"] {
                    if let Some(v) = b.get(k).filter(|v| !v.is_null()) {
                        body[k] = v.clone();
                    }
                }
                self.engine.replace(&ctx.sandbox, rec, body)?;
                Ok(json!({}))
            }
            _ => {
                let id = str_of(b, "id");
                let rec = self
                    .delivery_find(ctx, DELIVERY, id)
                    .ok_or_else(|| not_found("Delivery"))?;
                self.engine.delete(&ctx.sandbox, DELIVERY, &rec.id);
                Ok(json!({}))
            }
        }
    }

    /// Sources and destinations cannot be deleted while a delivery uses them.
    fn delete_named(
        &self,
        ctx: &RequestContext,
        ty: &str,
        name: &str,
        field: &str,
    ) -> Result<Value, CloudError> {
        let rec = self
            .delivery_find(ctx, ty, name)
            .ok_or_else(|| not_found("Resource"))?;
        let key = if field == "deliverySourceName" {
            json!(name)
        } else {
            rec.body["arn"].clone()
        };
        // Deliveries in other accounts can point at this destination.
        let scope = if field == "deliverySourceName" {
            parent(ctx)
        } else {
            String::new()
        };
        let in_use = self
            .engine
            .list(&ctx.sandbox, DELIVERY, &scope)
            .iter()
            .any(|d| d.body[field] == key);
        if in_use {
            return Err(error(
                ErrorKind::Conflict,
                "ConflictException",
                "The resource is in use by a delivery.",
            ));
        }
        self.engine.delete(&ctx.sandbox, ty, &rec.id);
        Ok(json!({}))
    }
}

#[cfg(test)]
mod tests {
    use super::policy_allows;
    use serde_json::json;

    fn doc(statements: serde_json::Value) -> String {
        json!({"Version": "2012-10-17", "Statement": statements}).to_string()
    }

    #[test]
    fn destination_policy_conditions_control_allow_and_deny() {
        let allow = json!({
            "Effect": "Allow", "Principal": "*", "Action": "logs:CreateDelivery",
            "Condition": {"StringEquals": {
                "aws:PrincipalAccount": ["111111111111", "222222222222"],
                "aws:RequestedRegion": "us-east-1"
            }}
        });
        let deny = json!({
            "Effect": "Deny", "Principal": "*", "Action": "logs:CreateDelivery",
            "Condition": {"StringEquals": {"aws:PrincipalAccount": "222222222222"}}
        });
        let policy = doc(json!([allow, deny]));
        assert!(policy_allows(&policy, "111111111111", "us-east-1"));
        assert!(!policy_allows(&policy, "111111111111", "us-west-2"));
        assert!(!policy_allows(&policy, "222222222222", "us-east-1"));
        assert!(!policy_allows(&policy, "333333333333", "us-east-1"));
    }

    #[test]
    fn destination_policy_needs_a_matching_allow_without_deny() {
        let allow = json!({"Effect": "Allow", "Principal": {"AWS": "111111111111"},
                           "Action": "logs:CreateDelivery", "Resource": "*"});
        assert!(policy_allows(
            &doc(allow.clone()),
            "111111111111",
            "us-east-1"
        ));
        assert!(!policy_allows(
            &doc(allow.clone()),
            "222222222222",
            "us-east-1"
        ));
        let root = json!({"Effect": "Allow", "Principal": {"AWS": ["arn:aws:iam::222222222222:root"]},
                          "Action": ["logs:*"]});
        assert!(policy_allows(&doc(root), "222222222222", "us-east-1"));
        let other_action =
            json!({"Effect": "Allow", "Principal": "*", "Action": "logs:PutLogEvents"});
        assert!(!policy_allows(
            &doc(other_action),
            "111111111111",
            "us-east-1"
        ));
        let deny = json!({"Effect": "Deny", "Principal": "*", "Action": "*"});
        assert!(!policy_allows(
            &doc(json!([allow, deny])),
            "111111111111",
            "us-east-1"
        ));
        assert!(!policy_allows("111111111111", "111111111111", "us-east-1"));
    }
}
