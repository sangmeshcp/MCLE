#![forbid(unsafe_code)]
//! Lake Formation: data lake settings, registered locations and permission grants, as records.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_aws::targets;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

const MAX_BATCH: usize = 20;

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let store = |ns| Store::new(host.state.clone(), ns);
    Arc::new(LakeFormation {
        host: host.clone(),
        settings: store("lakeformation-settings"),
        resources: store("lakeformation-resources"),
        grants: store("lakeformation-grants"),
        lock: Mutex::new(()),
    })
}

struct LakeFormation {
    host: Host,
    settings: Store<Value>,
    resources: Store<Value>,
    /// One record for each principal and resource of a catalog.
    grants: Store<Value>,
    lock: Mutex<()>,
}

struct Place {
    sb: SandboxId,
    account: String,
    region: String,
}

impl Place {
    fn of(ctx: &RequestContext) -> Place {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        Place {
            sb: ctx.sandbox.clone(),
            account,
            region,
        }
    }

    fn key(&self, rest: &str) -> String {
        format!("{}/{}/{rest}", self.account, self.region)
    }

    fn catalog(&self, id: &Value) -> String {
        id.as_str()
            .filter(|c| !c.is_empty())
            .unwrap_or(&self.account)
            .to_string()
    }
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidInputException")
}

fn missing(message: impl Into<String>) -> CloudError {
    CloudError::not_found(message).with_code("EntityNotFoundException")
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn default_settings() -> Value {
    let everyone = json!([{
        "Principal": {"DataLakePrincipalIdentifier": "IAM_ALLOWED_PRINCIPALS"},
        "Permissions": ["ALL"],
    }]);
    json!({
        "DataLakeAdmins": [],
        "ReadOnlyAdmins": [],
        "CreateDatabaseDefaultPermissions": everyone,
        "CreateTableDefaultPermissions": everyone,
        "TrustedResourceOwners": [],
        "AllowExternalDataFiltering": false,
        "ExternalDataFilteringAllowList": [],
        "AuthorizedSessionTagValueList": [],
    })
}

/// The one kind a `Resource` names, with its catalog filled in, and the permissions that can be
/// granted on that kind.
fn resource(place: &Place, given: &Value) -> Result<(Value, &'static [&'static str]), CloudError> {
    let mut members = given
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, v)| !v.is_null());
    let (Some((kind, body)), None) = (members.next(), members.next()) else {
        return Err(invalid("A Resource names exactly one resource"));
    };
    let (allowed, needed): (&'static [&'static str], &[&str]) = match kind.as_str() {
        "Catalog" => (
            &[
                "ALL",
                "ALTER",
                "CREATE_CATALOG",
                "CREATE_DATABASE",
                "DESCRIBE",
                "DROP",
            ],
            &[],
        ),
        "Database" => (
            &["ALL", "ALTER", "CREATE_TABLE", "DESCRIBE", "DROP"],
            &["Name"],
        ),
        "Table" => (
            &[
                "ALL", "ALTER", "DELETE", "DESCRIBE", "DROP", "INSERT", "SELECT",
            ],
            &["DatabaseName"],
        ),
        "TableWithColumns" => (&["SELECT"], &["DatabaseName", "Name"]),
        "DataLocation" => (&["DATA_LOCATION_ACCESS"], &["ResourceArn"]),
        other => return Err(invalid(format!("MCLE does not grant on {other} resources"))),
    };
    if let Some(m) = needed.iter().find(|m| text(&body[**m]).is_empty()) {
        return Err(invalid(format!("{kind} needs {m}")));
    }
    if kind == "Table" && text(&body["Name"]).is_empty() == body["TableWildcard"].is_null() {
        return Err(invalid("A Table has either a Name or a TableWildcard"));
    }
    if kind == "TableWithColumns"
        && body["ColumnNames"].is_null() == body["ColumnWildcard"].is_null()
    {
        return Err(invalid("Give either ColumnNames or a ColumnWildcard"));
    }
    let mut body = body.as_object().cloned().unwrap_or_default();
    body.retain(|_, v| !v.is_null());
    if kind != "Catalog" {
        let id = place.catalog(body.get("CatalogId").unwrap_or(&Value::Null));
        body.insert("CatalogId".into(), json!(id));
    }
    let mut out = Map::new();
    out.insert(kind.clone(), Value::Object(body));
    Ok((Value::Object(out), allowed))
}

fn permissions(given: &Value, allowed: &[&str]) -> Result<Vec<String>, CloudError> {
    let mut out = Vec::new();
    for p in given.as_array().into_iter().flatten() {
        let p = text(p);
        if !allowed.contains(&p) {
            return Err(invalid(format!(
                "Permission {p} does not apply to this resource"
            )));
        }
        if !out.iter().any(|o| o == p) {
            out.push(p.to_string());
        }
    }
    Ok(out)
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// A page of `items`, sorted by key; the token is the last key returned.
fn page(b: &Value, member: &str, mut items: Vec<(String, Value)>) -> Result<Value, CloudError> {
    let size = match &b["MaxResults"] {
        Value::Null => 100,
        v => v
            .as_u64()
            .filter(|n| (1..=1000).contains(n))
            .ok_or_else(|| invalid("MaxResults must be from 1 to 1000"))? as usize,
    };
    items.sort_by(|a, b| a.0.cmp(&b.0));
    let after = text(&b["NextToken"]);
    let mut rest = items.into_iter().filter(|(k, _)| k.as_str() > after);
    let mut out = Vec::new();
    let mut last = None;
    for (k, v) in rest.by_ref().take(size) {
        last = Some(k);
        out.push(v);
    }
    let mut body = json!({ member: out });
    if let (Some(_), Some(last)) = (rest.next(), last) {
        body["NextToken"] = json!(last);
    }
    Ok(body)
}

impl LakeFormation {
    fn now(&self) -> f64 {
        (self.host.clock.now().unix_timestamp_nanos() / 1_000_000) as f64 / 1000.0
    }

    fn settings_key(&self, place: &Place, b: &Value) -> String {
        place.key(&place.catalog(&b["CatalogId"]))
    }

    fn put_settings(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let given = b["DataLakeSettings"]
            .as_object()
            .ok_or_else(|| invalid("DataLakeSettings is required"))?;
        for member in ["DataLakeAdmins", "ReadOnlyAdmins"] {
            let count = given
                .get(member)
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            if count > 30 {
                return Err(invalid(format!("{member} holds at most 30 principals")));
            }
        }
        // The settings are replaced; members not given are empty.
        let mut settings = Map::new();
        for (k, v) in given {
            if !v.is_null() {
                settings.insert(k.clone(), v.clone());
            }
        }
        self.settings.put(
            &place.sb,
            &self.settings_key(place, b),
            &Value::Object(settings),
        )?;
        Ok(json!({}))
    }

    fn register(&self, place: &Place, b: &Value, update: bool) -> Result<Value, CloudError> {
        let arn = text(&b["ResourceArn"]);
        if !arn.starts_with("arn:") {
            return Err(invalid("ResourceArn is not an ARN"));
        }
        for member in ["WithFederation", "WithPrivilegedAccess"] {
            if b[member] == true {
                return Err(invalid(format!("MCLE does not support {member}")));
            }
        }
        let role = match (text(&b["RoleArn"]), b["UseServiceLinkedRole"] == true) {
            ("", true) if !update => format!(
                "arn:aws:iam::{}:role/aws-service-role/lakeformation.amazonaws.com/AWSServiceRoleForLakeFormationDataAccess",
                place.account
            ),
            (role, false) if !role.is_empty() => role.to_string(),
            _ => return Err(invalid("Give a RoleArn or UseServiceLinkedRole")),
        };
        let _guard = self.lock();
        let key = place.key(arn);
        let old = self.resources.get(&place.sb, &key);
        match (&old, update) {
            (Some(_), false) => {
                return Err(CloudError::new(
                    ErrorKind::AlreadyExists,
                    format!("{arn} is already registered"),
                )
                .with_code("AlreadyExistsException"))
            }
            (None, true) => return Err(missing(format!("{arn} is not registered"))),
            _ => {}
        }
        let mut record = json!({
            "ResourceArn": arn,
            "RoleArn": role,
            "LastModified": self.now(),
            "HybridAccessEnabled": b["HybridAccessEnabled"] == true,
        });
        if !b["ExpectedResourceOwnerAccount"].is_null() {
            record["ExpectedResourceOwnerAccount"] = b["ExpectedResourceOwnerAccount"].clone();
        }
        self.resources.put(&place.sb, &key, &record)?;
        Ok(json!({}))
    }

    fn registered(&self, place: &Place, b: &Value) -> Result<(String, Value), CloudError> {
        let arn = text(&b["ResourceArn"]);
        let key = place.key(arn);
        match self.resources.get(&place.sb, &key) {
            Some(r) if !arn.is_empty() => Ok((key, r)),
            _ => Err(missing(format!("{arn} is not registered"))),
        }
    }

    fn list_resources(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let mut filters = Vec::new();
        for f in b["FilterConditionList"].as_array().into_iter().flatten() {
            let field = match text(&f["Field"]) {
                "RESOURCE_ARN" => "ResourceArn",
                "ROLE_ARN" => "RoleArn",
                other => return Err(invalid(format!("MCLE does not filter by {other}"))),
            };
            let op = text(&f["ComparisonOperator"]);
            if !matches!(
                op,
                "EQ" | "NE" | "CONTAINS" | "NOT_CONTAINS" | "BEGINS_WITH" | "IN"
            ) {
                return Err(invalid(format!("MCLE does not compare with {op}")));
            }
            filters.push((field, op, strings(&f["StringValueList"])));
        }
        let items = self
            .resources
            .list(&place.sb, &place.key(""))
            .into_iter()
            .filter(|(_, r)| {
                filters.iter().all(|(field, op, values)| {
                    let have = text(&r[*field]);
                    let any = |test: &dyn Fn(&str) -> bool| values.iter().any(|v| test(v));
                    match *op {
                        "EQ" | "IN" => any(&|v| have == v),
                        "NE" => !any(&|v| have == v),
                        "CONTAINS" => any(&|v| have.contains(v)),
                        "NOT_CONTAINS" => !any(&|v| have.contains(v)),
                        _ => any(&|v| have.starts_with(v)),
                    }
                })
            })
            .collect();
        page(b, "ResourceInfoList", items)
    }

    /// Adds permissions to, or takes them from, a principal's grant on a resource.
    fn change(
        &self,
        place: &Place,
        catalog: &Value,
        b: &Value,
        revoke: bool,
    ) -> Result<(), CloudError> {
        let principal = text(&b["Principal"]["DataLakePrincipalIdentifier"]);
        if principal.is_empty() {
            return Err(invalid("Principal is required"));
        }
        if !b["Condition"].is_null() {
            return Err(invalid("MCLE does not support grant conditions"));
        }
        let (resource, allowed) = resource(place, &b["Resource"])?;
        let granted = permissions(&b["Permissions"], allowed)?;
        let option = permissions(&b["PermissionsWithGrantOption"], allowed)?;
        if granted.is_empty() && option.is_empty() {
            return Err(invalid("Permissions is required"));
        }
        let catalog = place.catalog(catalog);
        let key = place.key(&format!("{catalog}/{principal}/{resource}"));
        let old = self.grants.get(&place.sb, &key);
        let (mut have, mut with) = old.as_ref().map_or_else(Default::default, |r| {
            (
                strings(&r["Permissions"]),
                strings(&r["PermissionsWithGrantOption"]),
            )
        });
        if revoke {
            let held = |p: &String| have.contains(p);
            if !granted.iter().all(held) || !option.iter().all(|p| with.contains(p)) {
                // Terraform revokes until AWS answers with this prefix.
                return Err(invalid(if old.is_none() {
                    "No permissions revoked. Grantee has no permissions on the resource"
                } else {
                    "No permissions revoked. Grantee does not hold the permissions to revoke"
                }));
            }
            have.retain(|p| !granted.contains(p));
            with.retain(|p| !option.contains(p) && !granted.contains(p));
        } else {
            for p in granted.iter().chain(&option) {
                if !have.contains(p) {
                    have.push(p.clone());
                }
            }
            for p in option {
                if !with.contains(&p) {
                    with.push(p);
                }
            }
        }
        if have.is_empty() {
            self.grants.delete(&place.sb, &key);
            return Ok(());
        }
        let record = json!({
            "Principal": {"DataLakePrincipalIdentifier": principal},
            "Resource": resource,
            "Permissions": have,
            "PermissionsWithGrantOption": with,
            "LastUpdated": self.now(),
            "_catalog": catalog,
        });
        self.grants.put(&place.sb, &key, &record)
    }

    fn batch(&self, place: &Place, b: &Value, revoke: bool) -> Result<Value, CloudError> {
        let entries = b["Entries"].as_array().cloned().unwrap_or_default();
        if entries.is_empty() || entries.len() > MAX_BATCH {
            return Err(invalid("Entries holds 1 to 20 entries"));
        }
        let _guard = self.lock();
        let failures: Vec<Value> = entries
            .iter()
            .filter_map(|e| {
                let error = self.change(place, &b["CatalogId"], e, revoke).err()?;
                Some(json!({
                    "RequestEntry": e,
                    "Error": {"ErrorCode": error.code, "ErrorMessage": error.message},
                }))
            })
            .collect();
        Ok(json!({ "Failures": failures }))
    }

    fn list_permissions(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let catalog = place.catalog(&b["CatalogId"]);
        let principal = b["Principal"]["DataLakePrincipalIdentifier"].as_str();
        let wanted = match &b["Resource"] {
            Value::Null => None,
            given => Some(resource(place, given)?.0),
        };
        let kind = match b["ResourceType"].as_str() {
            None | Some("ANY_RESOURCE") => None,
            Some("CATALOG") => Some("Catalog"),
            Some("DATABASE") => Some("Database"),
            Some("TABLE") => Some("Table"),
            Some("DATA_LOCATION") => Some("DataLocation"),
            Some(other) => return Err(invalid(format!("MCLE holds no {other} grants"))),
        };
        // A table's grants include those on its columns.
        let matches = |have: &Value, want: &Value| {
            have == want
                || (!want["Table"].is_null()
                    && ["CatalogId", "DatabaseName", "Name"]
                        .iter()
                        .all(|m| have["TableWithColumns"][*m] == want["Table"][*m]))
        };
        let items = self
            .grants
            .list(&place.sb, &place.key(&format!("{catalog}/")))
            .into_iter()
            .filter(|(_, g)| {
                principal.is_none_or(|p| g["Principal"]["DataLakePrincipalIdentifier"] == p)
                    && wanted.as_ref().is_none_or(|w| matches(&g["Resource"], w))
                    && kind.is_none_or(|k| {
                        !g["Resource"][k].is_null()
                            || (k == "Table" && !g["Resource"]["TableWithColumns"].is_null())
                    })
            })
            .map(|(k, mut g)| {
                if let Some(o) = g.as_object_mut() {
                    o.remove("_catalog");
                }
                (k, g)
            })
            .collect();
        page(b, "PrincipalResourcePermissions", items)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn call(&self, place: &Place, op: &str, b: &Value) -> Result<Value, CloudError> {
        match op {
            "GetDataLakeSettings" => Ok(json!({ "DataLakeSettings": self
                .settings
                .get(&place.sb, &self.settings_key(place, b))
                .unwrap_or_else(default_settings) })),
            "PutDataLakeSettings" => self.put_settings(place, b),
            "RegisterResource" => self.register(place, b, false),
            "UpdateResource" => self.register(place, b, true),
            "DescribeResource" => Ok(json!({ "ResourceInfo": self.registered(place, b)?.1 })),
            "ListResources" => self.list_resources(place, b),
            "DeregisterResource" => {
                let _guard = self.lock();
                let (key, _) = self.registered(place, b)?;
                self.resources.delete(&place.sb, &key);
                Ok(json!({}))
            }
            "GrantPermissions" | "RevokePermissions" => {
                let _guard = self.lock();
                self.change(place, &b["CatalogId"], b, op == "RevokePermissions")?;
                Ok(json!({}))
            }
            "BatchGrantPermissions" => self.batch(place, b, false),
            "BatchRevokePermissions" => self.batch(place, b, true),
            "ListPermissions" => self.list_permissions(place, b),
            other => Err(CloudError::not_implemented("lakeformation", other)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for LakeFormation {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let b = &input.body;
        if matches!(meta.name, "RegisterResource" | "UpdateResource") {
            if let Some(role) = b["RoleArn"].as_str() {
                targets::pass_role(&self.host, ctx, role, "lakeformation.amazonaws.com").await?;
            }
        }
        self.call(&Place::of(ctx), meta.name, b).map(OpOutput::json)
    }
}
