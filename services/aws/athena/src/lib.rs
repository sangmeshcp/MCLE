#![forbid(unsafe_code)]
//! The definitions Amazon Athena keeps: workgroups, data catalogs, named queries and prepared
//! statements, and the Glue Data Catalog seen through Athena. Queries run only on Trino, when
//! the user turns that on; otherwise `StartQueryExecution` is refused.

#[path = "../gen/mod.rs"]
pub mod gen;

mod queries;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

const WORKGROUP: &str = "workgroup";
const CATALOG: &str = "datacatalog";
const QUERY: &str = "namedquery";
const STATEMENT: &str = "statement";
const TAGS: &str = "tags";
const PRIMARY: &str = "primary";
const GLUE_CATALOG: &str = "AwsDataCatalog";
const PAGE: usize = 50;

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidRequestException")
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn location(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn key(ctx: &RequestContext, kind: &str, id: &str) -> String {
    let (a, r) = location(ctx);
    format!("{a}/{r}/{kind}/{id}")
}

fn check_name(name: &str) -> Result<(), CloudError> {
    let ok = (1..=128).contains(&name.len())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c));
    ok.then_some(())
        .ok_or_else(|| invalid(format!("{name:?} is not a valid name.")))
}

fn page(body: &Value, member: &str, items: Vec<Value>) -> Result<Value, CloudError> {
    let start = match body["NextToken"].as_str() {
        None | Some("") => 0,
        Some(t) => t
            .parse::<usize>()
            .map_err(|_| invalid("NextToken is not valid."))?,
    };
    let size = body["MaxResults"]
        .as_u64()
        .map_or(PAGE, |n| (n as usize).clamp(1, PAGE));
    let end = items.len().min(start.saturating_add(size));
    let mut out = json!({ member: items.get(start..end).unwrap_or_default() });
    if end < items.len() {
        out["NextToken"] = json!(end.to_string());
    }
    Ok(out)
}

/// Refuses a string longer than the API allows.
fn check_length(body: &Value, k: &str, max: usize) -> Result<(), CloudError> {
    (text(body, k).len() <= max)
        .then_some(())
        .ok_or_else(|| invalid(format!("{k} can have {max} characters.")))
}

fn check_configuration(config: &Value) -> Result<(), CloudError> {
    let output = &config["ResultConfiguration"]["OutputLocation"];
    if !output.is_null() && !output.as_str().is_some_and(|o| o.starts_with("s3://")) {
        return Err(invalid("OutputLocation must be an s3:// location."));
    }
    let cutoff = &config["BytesScannedCutoffPerQuery"];
    if !cutoff.is_null() && cutoff.as_u64().is_none_or(|n| n < 10_000_000) {
        return Err(invalid(
            "BytesScannedCutoffPerQuery must be at least 10000000.",
        ));
    }
    Ok(())
}

/// The parameters a catalog of `kind` cannot do without.
fn check_catalog(kind: &str, parameters: &Value) -> Result<(), CloudError> {
    let has = |k: &str| !text(parameters, k).is_empty();
    let (ok, needed) = match kind {
        "GLUE" => (has("catalog-id"), "catalog-id"),
        "HIVE" => (has("metadata-function"), "metadata-function"),
        "LAMBDA" => (
            has("function") || has("metadata-function") && has("record-function"),
            "function, or metadata-function and record-function",
        ),
        _ => return Err(invalid("MCLE keeps LAMBDA, GLUE and HIVE data catalogs.")),
    };
    ok.then_some(())
        .ok_or_else(|| invalid(format!("A {kind} data catalog needs {needed}.")))
}

fn engine_version(sent: &Value) -> Value {
    let selected = sent["SelectedEngineVersion"].as_str().unwrap_or("AUTO");
    let effective = if selected == "AUTO" {
        "Athena engine version 3"
    } else {
        selected
    };
    json!({"SelectedEngineVersion": selected, "EffectiveEngineVersion": effective})
}

fn default_configuration() -> Value {
    json!({
        "ResultConfiguration": {}, "EnforceWorkGroupConfiguration": true,
        "PublishCloudWatchMetricsEnabled": false, "RequesterPaysEnabled": false,
        "EngineVersion": engine_version(&Value::Null),
    })
}

/// Sets what `ConfigurationUpdates` names and drops what its `Remove*` flags name.
fn apply_updates(config: &mut Value, updates: &Value) {
    for (k, v) in updates.as_object().into_iter().flatten() {
        match k.as_str() {
            "ResultConfigurationUpdates" => {
                for (k, v) in v.as_object().into_iter().flatten() {
                    match k.strip_prefix("Remove") {
                        Some(member) if *v == true => {
                            if let Some(o) = config["ResultConfiguration"].as_object_mut() {
                                o.remove(member);
                            }
                        }
                        Some(_) => {}
                        None => config["ResultConfiguration"][k] = v.clone(),
                    }
                }
            }
            "EngineVersion" => config[k] = engine_version(v),
            k if k.starts_with("Remove") => {
                if *v == true {
                    if let Some(o) = config.as_object_mut() {
                        o.remove(k.trim_start_matches("Remove"));
                    }
                }
            }
            k => config[k] = v.clone(),
        }
    }
}

/// The members of a request whatever its protocol: restJson1 sends some in the path and query.
fn members(input: &OpInput) -> Value {
    let mut body = match &input.body {
        Value::Object(o) => o.clone(),
        _ => Map::new(),
    };
    for (k, v) in &input.query {
        match k.as_str() {
            "TagKeys" => {
                if let Some(list) = body.entry(k).or_insert_with(|| json!([])).as_array_mut() {
                    list.push(json!(v));
                }
            }
            "MaxResults" => {
                body.insert(k.clone(), json!(v.parse::<u64>().ok()));
            }
            "RecursiveDeleteOption" => {
                body.insert(k.clone(), json!(v == "true"));
            }
            _ => {
                body.insert(k.clone(), json!(v));
            }
        }
    }
    for (k, v) in &input.path_params {
        body.insert(k.clone(), json!(v));
    }
    Value::Object(body)
}

struct Athena {
    host: Host,
    records: Store<Value>,
    /// Written by `glue`.
    glue: Store<Value>,
    changes: Mutex<()>,
    queries: Arc<queries::Queries>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Athena {
        host: host.clone(),
        records: Store::new(host.state.clone(), "athena"),
        glue: Store::new(host.state.clone(), "glue"),
        changes: Mutex::new(()),
        queries: queries::Queries::new(host, Store::new(host.state.clone(), "athena")),
    })
}

impl Athena {
    fn now(&self) -> f64 {
        self.host.clock.now().unix_timestamp_nanos() as f64 / 1e9
    }

    fn arn(ctx: &RequestContext, kind: &str, name: &str) -> String {
        let (account, region) = location(ctx);
        format!("arn:aws:athena:{region}:{account}:{kind}/{name}")
    }

    fn get(&self, ctx: &RequestContext, kind: &str, id: &str) -> Option<Value> {
        self.records.get(&ctx.sandbox, &key(ctx, kind, id))
    }

    fn put(&self, ctx: &RequestContext, kind: &str, id: &str, v: &Value) -> Result<(), CloudError> {
        self.records.put(&ctx.sandbox, &key(ctx, kind, id), v)?;
        Ok(())
    }

    fn delete(&self, ctx: &RequestContext, kind: &str, id: &str) {
        self.records.delete(&ctx.sandbox, &key(ctx, kind, id));
    }

    fn all(&self, ctx: &RequestContext, kind: &str, prefix: &str) -> Vec<Value> {
        self.records
            .list(&ctx.sandbox, &key(ctx, kind, prefix))
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    fn workgroup(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        self.get(ctx, WORKGROUP, name)
            .or_else(|| {
                (name == PRIMARY).then(|| {
                    let mut config = default_configuration();
                    config["EnforceWorkGroupConfiguration"] = json!(false);
                    json!({"Name": PRIMARY, "State": "ENABLED", "Description": "",
                           "Configuration": config, "CreationTime": 0})
                })
            })
            .ok_or_else(|| invalid(format!("WorkGroup {name} is not found.")))
    }

    fn catalog(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        self.get(ctx, CATALOG, name)
            .or_else(|| {
                (name == GLUE_CATALOG)
                    .then(|| json!({"Name": GLUE_CATALOG, "Type": "GLUE", "Parameters": {}}))
            })
            .ok_or_else(|| invalid(format!("Data catalog {name} was not found.")))
    }

    fn query(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        self.get(ctx, QUERY, id)
            .ok_or_else(|| invalid(format!("NamedQuery {id} was not found.")))
    }

    fn statement(
        &self,
        ctx: &RequestContext,
        workgroup: &str,
        name: &str,
    ) -> Result<Value, CloudError> {
        self.get(ctx, STATEMENT, &format!("{workgroup}/{name}"))
            .ok_or_else(|| {
                CloudError::invalid(format!("PreparedStatement {name} was not found."))
                    .with_code("ResourceNotFoundException")
            })
    }

    fn tags(&self, ctx: &RequestContext, arn: &str) -> Map<String, Value> {
        self.get(ctx, TAGS, arn)
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    }

    fn add_tags(&self, ctx: &RequestContext, arn: &str, list: &Value) -> Result<(), CloudError> {
        let mut tags = self.tags(ctx, arn);
        for t in list.as_array().into_iter().flatten() {
            let k = text(t, "Key");
            if k.is_empty() || k.len() > 128 || k.starts_with("aws:") {
                return Err(invalid(
                    "A tag key is 1 to 128 characters and not aws: prefixed.",
                ));
            }
            tags.insert(k.into(), json!(text(t, "Value")));
        }
        if tags.len() > 50 {
            return Err(invalid("A resource can have 50 tags."));
        }
        self.put(ctx, TAGS, arn, &Value::Object(tags))
    }

    /// The canonical ARN of the workgroup or data catalog `ResourceARN` names. A client that
    /// skips looking up its account, as the Terraform provider can, leaves the account empty.
    fn tagged(&self, ctx: &RequestContext, body: &Value) -> Result<String, CloudError> {
        let arn = text(body, "ResourceARN");
        let (account, region) = location(ctx);
        let found = arn
            .strip_prefix(&format!("arn:aws:athena:{region}:"))
            .and_then(|rest| rest.split_once(':'))
            .filter(|(a, _)| a.is_empty() || *a == account)
            .and_then(|(_, rest)| rest.split_once('/'))
            .filter(|(kind, name)| match *kind {
                WORKGROUP => self.workgroup(ctx, name).is_ok(),
                CATALOG => self.catalog(ctx, name).is_ok(),
                _ => false,
            })
            .map(|(kind, name)| Self::arn(ctx, kind, name));
        found.ok_or_else(|| {
            CloudError::invalid(format!("Resource {arn} was not found."))
                .with_code("ResourceNotFoundException")
        })
    }

    fn create_workgroup(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let name = text(body, "Name");
        check_name(name)?;
        if self.workgroup(ctx, name).is_ok() {
            return Err(invalid(format!("WorkGroup {name} is already created.")));
        }
        let mut config = default_configuration();
        for (k, v) in body["Configuration"].as_object().into_iter().flatten() {
            config[k] = if k == "EngineVersion" {
                engine_version(v)
            } else {
                v.clone()
            };
        }
        check_configuration(&config)?;
        check_length(body, "Description", 1024)?;
        let group = json!({"Name": name, "State": "ENABLED", "Description": text(body, "Description"),
                           "Configuration": config, "CreationTime": self.now()});
        self.add_tags(ctx, &Self::arn(ctx, WORKGROUP, name), &body["Tags"])?;
        self.put(ctx, WORKGROUP, name, &group)?;
        Ok(json!({}))
    }

    fn update_workgroup(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let name = text(body, "WorkGroup");
        let mut group = self.workgroup(ctx, name)?;
        if let Some(d) = body["Description"].as_str() {
            group["Description"] = json!(d);
        }
        match body["State"].as_str() {
            None => {}
            Some("DISABLED") if name == PRIMARY => {
                return Err(invalid("The primary workgroup cannot be disabled."))
            }
            Some(s @ ("ENABLED" | "DISABLED")) => group["State"] = json!(s),
            Some(_) => return Err(invalid("State must be ENABLED or DISABLED.")),
        }
        apply_updates(&mut group["Configuration"], &body["ConfigurationUpdates"]);
        check_configuration(&group["Configuration"])?;
        check_length(body, "Description", 1024)?;
        self.put(ctx, WORKGROUP, name, &group)?;
        Ok(json!({}))
    }

    fn delete_workgroup(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let name = text(body, "WorkGroup");
        if name == PRIMARY {
            return Err(invalid("The primary workgroup cannot be deleted."));
        }
        self.workgroup(ctx, name)?;
        let queries: Vec<Value> = self
            .all(ctx, QUERY, "")
            .into_iter()
            .filter(|q| q["WorkGroup"] == name)
            .collect();
        let statements = self.all(ctx, STATEMENT, &format!("{name}/"));
        if body["RecursiveDeleteOption"] != true && !(queries.is_empty() && statements.is_empty()) {
            return Err(invalid(format!("WorkGroup {name} is not empty.")));
        }
        for q in &queries {
            self.delete(ctx, QUERY, text(q, "NamedQueryId"));
        }
        for s in &statements {
            self.delete(
                ctx,
                STATEMENT,
                &format!("{name}/{}", text(s, "StatementName")),
            );
        }
        self.delete(ctx, TAGS, &Self::arn(ctx, WORKGROUP, name));
        self.delete(ctx, WORKGROUP, name);
        Ok(json!({}))
    }

    fn set_catalog(
        &self,
        ctx: &RequestContext,
        body: &Value,
        create: bool,
    ) -> Result<Value, CloudError> {
        let name = text(body, "Name");
        check_name(name)?;
        if name == GLUE_CATALOG {
            return Err(invalid("AwsDataCatalog cannot be changed."));
        }
        check_length(body, "Description", 1024)?;
        let mut catalog = if create {
            if self.get(ctx, CATALOG, name).is_some() {
                return Err(invalid(format!("Data catalog {name} already exists.")));
            }
            json!({"Name": name, "Type": text(body, "Type"), "Parameters": {}})
        } else {
            let old = self.catalog(ctx, name)?;
            if body["Type"].as_str().is_some_and(|t| old["Type"] != t) {
                return Err(invalid("The type of a data catalog cannot be changed."));
            }
            old
        };
        for k in ["Description", "Parameters"] {
            if !body[k].is_null() {
                catalog[k] = body[k].clone();
            }
        }
        check_catalog(text(&catalog, "Type"), &catalog["Parameters"])?;
        if create {
            self.add_tags(ctx, &Self::arn(ctx, CATALOG, name), &body["Tags"])?;
        }
        self.put(ctx, CATALOG, name, &catalog)?;
        Ok(if create {
            json!({ "DataCatalog": catalog })
        } else {
            json!({})
        })
    }

    fn create_query(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let workgroup = body["WorkGroup"].as_str().unwrap_or(PRIMARY);
        self.workgroup(ctx, workgroup)?;
        for k in ["Name", "Database", "QueryString"] {
            if text(body, k).is_empty() {
                return Err(invalid(format!("{k} is required.")));
            }
        }
        check_name(text(body, "Name"))?;
        check_length(body, "Database", 255)?;
        check_length(body, "QueryString", 262_144)?;
        check_length(body, "Description", 1024)?;
        // A repeated request with the same token is the same query.
        let token = body["ClientRequestToken"].as_str();
        if let Some(found) = self
            .all(ctx, QUERY, "")
            .into_iter()
            .find(|q| token.is_some() && q["_token"].as_str() == token)
        {
            let same = ["Name", "Database", "QueryString"]
                .iter()
                .all(|k| found[k] == body[k]);
            if !same || found["WorkGroup"] != workgroup {
                return Err(invalid(
                    "ClientRequestToken was used for a different request.",
                ));
            }
            return Ok(json!({ "NamedQueryId": found["NamedQueryId"] }));
        }
        let id = self.host.ids.uuid().to_string();
        let mut query = json!({"NamedQueryId": id, "Name": body["Name"], "Database": body["Database"],
                               "QueryString": body["QueryString"], "WorkGroup": workgroup, "_token": token});
        if let Some(d) = body["Description"].as_str() {
            query["Description"] = json!(d);
        }
        self.put(ctx, QUERY, &id, &query)?;
        Ok(json!({ "NamedQueryId": id }))
    }

    fn public_query(mut q: Value) -> Value {
        if let Some(o) = q.as_object_mut() {
            o.remove("_token");
        }
        q
    }

    fn set_statement(
        &self,
        ctx: &RequestContext,
        body: &Value,
        create: bool,
    ) -> Result<Value, CloudError> {
        let workgroup = text(body, "WorkGroup");
        self.workgroup(ctx, workgroup)?;
        let name = text(body, "StatementName");
        let ok = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && name.len() <= 256
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_@:".contains(&c));
        if !ok {
            return Err(invalid("StatementName is not valid."));
        }
        if text(body, "QueryStatement").is_empty() {
            return Err(invalid("QueryStatement is required."));
        }
        check_length(body, "QueryStatement", 262_144)?;
        check_length(body, "Description", 1024)?;
        let id = format!("{workgroup}/{name}");
        if create {
            if self.get(ctx, STATEMENT, &id).is_some() {
                return Err(invalid(format!("PreparedStatement {name} already exists.")));
            }
        } else {
            self.statement(ctx, workgroup, name)?;
        }
        let mut s = json!({"StatementName": name, "WorkGroupName": workgroup,
                           "QueryStatement": body["QueryStatement"], "LastModifiedTime": self.now()});
        if let Some(d) = body["Description"].as_str() {
            s["Description"] = json!(d);
        }
        self.put(ctx, STATEMENT, &id, &s)?;
        Ok(json!({}))
    }

    // ----- the Glue catalog

    fn glue(&self, ctx: &RequestContext, kind: &str, id: &str) -> Vec<Value> {
        self.glue
            .list(&ctx.sandbox, &key(ctx, kind, id))
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    fn check_glue(&self, ctx: &RequestContext, body: &Value) -> Result<(), CloudError> {
        let name = text(body, "CatalogName");
        let catalog = self.catalog(ctx, name)?;
        let id = text(&catalog["Parameters"], "catalog-id");
        if catalog["Type"] == "GLUE" && (id.is_empty() || id == location(ctx).0) {
            Ok(())
        } else {
            Err(
                invalid("MCLE only reads metadata from the account's own Glue catalog.")
                    .with_code("MetadataException"),
            )
        }
    }

    fn glue_record(&self, ctx: &RequestContext, kind: &str, id: &str) -> Result<Value, CloudError> {
        self.glue
            .get(&ctx.sandbox, &key(ctx, kind, id))
            .ok_or_else(|| {
                CloudError::invalid(format!("{kind} {id} was not found."))
                    .with_code("MetadataException")
            })
    }

    fn database_out(d: &Value) -> Value {
        let mut out = json!({"Name": d["Name"], "Parameters": d["Parameters"].as_object().cloned().unwrap_or_default()});
        if let Some(s) = d["Description"].as_str() {
            out["Description"] = json!(s);
        }
        out
    }

    fn table_out(t: &Value) -> Value {
        let mut out = json!({
            "Name": t["Name"], "CreateTime": t["CreateTime"],
            "Columns": t["StorageDescriptor"]["Columns"].as_array().cloned().unwrap_or_default(),
            "PartitionKeys": t["PartitionKeys"].as_array().cloned().unwrap_or_default(),
            "Parameters": t["Parameters"].as_object().cloned().unwrap_or_default(),
        });
        if let Some(s) = t["TableType"].as_str() {
            out["TableType"] = json!(s);
        }
        out
    }

    fn serve(&self, ctx: &RequestContext, op: &str, body: &Value) -> Result<Value, CloudError> {
        let _guard = self.changes.lock().unwrap_or_else(|e| e.into_inner());
        let name = text(body, "Name");
        let workgroup = text(body, "WorkGroup");
        match op {
            "CreateWorkGroup" => self.create_workgroup(ctx, body),
            "GetWorkGroup" => Ok(json!({ "WorkGroup": self.workgroup(ctx, workgroup)? })),
            "UpdateWorkGroup" => self.update_workgroup(ctx, body),
            "DeleteWorkGroup" => self.delete_workgroup(ctx, body),
            "ListWorkGroups" => {
                let mut groups = self.all(ctx, WORKGROUP, "");
                if !groups.iter().any(|g| g["Name"] == PRIMARY) {
                    groups.insert(0, self.workgroup(ctx, PRIMARY)?);
                }
                let list = groups
                    .iter()
                    .map(|g| {
                        json!({"Name": g["Name"], "State": g["State"], "Description": g["Description"],
                               "CreationTime": g["CreationTime"],
                               "EngineVersion": g["Configuration"]["EngineVersion"]})
                    })
                    .collect();
                page(body, "WorkGroups", list)
            }
            "CreateDataCatalog" => self.set_catalog(ctx, body, true),
            "UpdateDataCatalog" => self.set_catalog(ctx, body, false),
            "GetDataCatalog" => Ok(json!({ "DataCatalog": self.catalog(ctx, name)? })),
            "ListDataCatalogs" => {
                let mut all = vec![self.catalog(ctx, GLUE_CATALOG)?];
                all.extend(self.all(ctx, CATALOG, ""));
                let list = all
                    .iter()
                    .map(|c| json!({"CatalogName": c["Name"], "Type": c["Type"]}))
                    .collect();
                page(body, "DataCatalogsSummary", list)
            }
            "DeleteDataCatalog" => {
                if name == GLUE_CATALOG {
                    return Err(invalid("AwsDataCatalog cannot be deleted."));
                }
                let catalog = self.catalog(ctx, name)?;
                self.delete(ctx, CATALOG, name);
                self.delete(ctx, TAGS, &Self::arn(ctx, CATALOG, name));
                Ok(json!({ "DataCatalog": catalog }))
            }
            "CreateNamedQuery" => self.create_query(ctx, body),
            "GetNamedQuery" => {
                let q = self.query(ctx, text(body, "NamedQueryId"))?;
                Ok(json!({ "NamedQuery": Self::public_query(q) }))
            }
            "BatchGetNamedQuery" => {
                let (mut found, mut lost) = (Vec::new(), Vec::new());
                for id in body["NamedQueryIds"].as_array().into_iter().flatten() {
                    match id.as_str().and_then(|i| self.get(ctx, QUERY, i)) {
                        Some(q) => found.push(Self::public_query(q)),
                        None => {
                            lost.push(json!({"NamedQueryId": id, "ErrorMessage": "Not found."}))
                        }
                    }
                }
                Ok(json!({"NamedQueries": found, "UnprocessedNamedQueryIds": lost}))
            }
            "ListNamedQueries" => {
                let workgroup = body["WorkGroup"].as_str().unwrap_or(PRIMARY);
                self.workgroup(ctx, workgroup)?;
                let ids = self
                    .all(ctx, QUERY, "")
                    .iter()
                    .filter(|q| q["WorkGroup"] == workgroup)
                    .map(|q| q["NamedQueryId"].clone())
                    .collect();
                page(body, "NamedQueryIds", ids)
            }
            "UpdateNamedQuery" => {
                let id = text(body, "NamedQueryId");
                let mut q = self.query(ctx, id)?;
                check_length(body, "QueryString", 262_144)?;
                check_length(body, "Description", 1024)?;
                for k in ["Name", "QueryString"] {
                    if text(body, k).is_empty() {
                        return Err(invalid(format!("{k} is required.")));
                    }
                    q[k] = body[k].clone();
                }
                if let Some(d) = body["Description"].as_str() {
                    q["Description"] = json!(d);
                }
                self.put(ctx, QUERY, id, &q)?;
                Ok(json!({}))
            }
            "DeleteNamedQuery" => {
                let id = text(body, "NamedQueryId");
                self.query(ctx, id)?;
                self.delete(ctx, QUERY, id);
                Ok(json!({}))
            }
            "CreatePreparedStatement" => self.set_statement(ctx, body, true),
            "UpdatePreparedStatement" => self.set_statement(ctx, body, false),
            "GetPreparedStatement" => {
                let s = self.statement(ctx, workgroup, text(body, "StatementName"))?;
                Ok(json!({ "PreparedStatement": s }))
            }
            "BatchGetPreparedStatement" => {
                let (mut found, mut lost) = (Vec::new(), Vec::new());
                for n in body["PreparedStatementNames"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    match self.statement(ctx, workgroup, n.as_str().unwrap_or_default()) {
                        Ok(s) => found.push(s),
                        Err(e) => lost.push(json!({"StatementName": n, "ErrorCode": e.code,
                                                   "ErrorMessage": e.message})),
                    }
                }
                Ok(json!({"PreparedStatements": found, "UnprocessedPreparedStatementNames": lost}))
            }
            "ListPreparedStatements" => {
                self.workgroup(ctx, workgroup)?;
                let list = self
                    .all(ctx, STATEMENT, &format!("{workgroup}/"))
                    .iter()
                    .map(|s| json!({"StatementName": s["StatementName"], "LastModifiedTime": s["LastModifiedTime"]}))
                    .collect();
                page(body, "PreparedStatements", list)
            }
            "DeletePreparedStatement" => {
                let n = text(body, "StatementName");
                self.statement(ctx, workgroup, n)?;
                self.delete(ctx, STATEMENT, &format!("{workgroup}/{n}"));
                Ok(json!({}))
            }
            "GetDatabase" => {
                self.check_glue(ctx, body)?;
                let db = text(body, "DatabaseName").to_lowercase();
                let d = self.glue_record(ctx, "database", &db)?;
                Ok(json!({ "Database": Self::database_out(&d) }))
            }
            "ListDatabases" => {
                self.check_glue(ctx, body)?;
                let list = self
                    .glue(ctx, "database", "")
                    .iter()
                    .map(Self::database_out)
                    .collect();
                page(body, "DatabaseList", list)
            }
            "GetTableMetadata" => {
                self.check_glue(ctx, body)?;
                let id = format!("{}/{}", text(body, "DatabaseName"), text(body, "TableName"))
                    .to_lowercase();
                let t = self.glue_record(ctx, "table", &id)?;
                Ok(json!({ "TableMetadata": Self::table_out(&t) }))
            }
            "ListTableMetadata" => {
                self.check_glue(ctx, body)?;
                if !body["Expression"].is_null() {
                    return Err(invalid(
                        "MCLE does not filter table metadata by Expression.",
                    ));
                }
                let db = text(body, "DatabaseName").to_lowercase();
                self.glue_record(ctx, "database", &db)?;
                let list = self
                    .glue(ctx, "table", &format!("{db}/"))
                    .iter()
                    .map(Self::table_out)
                    .collect();
                page(body, "TableMetadataList", list)
            }
            "TagResource" => {
                let arn = self.tagged(ctx, body)?;
                self.add_tags(ctx, &arn, &body["Tags"])?;
                Ok(json!({}))
            }
            "UntagResource" => {
                let arn = self.tagged(ctx, body)?;
                let mut tags = self.tags(ctx, &arn);
                for k in body["TagKeys"].as_array().into_iter().flatten() {
                    tags.remove(k.as_str().unwrap_or_default());
                }
                self.put(ctx, TAGS, &arn, &Value::Object(tags))?;
                Ok(json!({}))
            }
            "ListTagsForResource" => {
                let arn = self.tagged(ctx, body)?;
                let list: Vec<Value> = self
                    .tags(ctx, &arn)
                    .into_iter()
                    .map(|(k, v)| json!({"Key": k, "Value": v}))
                    .collect();
                page(body, "Tags", list)
            }
            "StartQueryExecution" => {
                let mut e = CloudError::not_implemented("athena", op);
                e.message = "MCLE runs no query unless MCLE_ATHENA_QUERIES=trino and --sidecars \
                             are set; no query results are made up."
                    .into();
                Err(e)
            }
            name => Err(CloudError::not_implemented("athena", name)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Athena {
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
        let body = members(&input);
        let q = &self.queries;
        Ok(OpOutput::json(match meta.name {
            "StartQueryExecution" if queries::enabled() => {
                let name = body["WorkGroup"].as_str().unwrap_or(PRIMARY);
                let workgroup = self.workgroup(ctx, name)?;
                q.start(ctx, &body, &workgroup).await?
            }
            "GetQueryExecution" if queries::enabled() => q.get(ctx, &body)?,
            "BatchGetQueryExecution" if queries::enabled() => q.batch_get(ctx, &body)?,
            "ListQueryExecutions" if queries::enabled() => q.list(ctx, &body)?,
            "StopQueryExecution" if queries::enabled() => q.stop(ctx, &body)?,
            "GetQueryResults" if queries::enabled() => q.results(ctx, &body)?,
            name => self.serve(ctx, name, &body)?,
        }))
    }
}
