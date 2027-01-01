//! What hangs off databases and tables: user-defined functions, partition indexes, column
//! statistics, batch partition updates, and the resource policy and extra catalogs.

use crate::{
    copy, invalid, key, location, missing, name_matches, name_of, page, text, Glue, PARTITION,
    VALUE,
};
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Value};

pub(crate) const FUNCTION: &str = "function";
pub(crate) const INDEX: &str = "partitionindex";
pub(crate) const COLUMN_STATS: &str = "columnstats";
pub(crate) const PARTITION_STATS: &str = "partitionstats";
const POLICY: &str = "resourcepolicy";
const EXTRA_CATALOG: &str = "catalogs";

const FUNCTION_MEMBERS: [&str; 6] = [
    "ClassName",
    "OwnerName",
    "OwnerType",
    "FunctionType",
    "ResourceUris",
    "FunctionName",
];

/// The indexes of `CreatePartitionIndex` and `CreateTable`, checked against the partition keys.
pub(crate) fn check_indexes(table: &Value, indexes: &[Value]) -> Result<Vec<Value>, CloudError> {
    if indexes.len() > 3 {
        return Err(CloudError::invalid("A table can have 3 partition indexes.")
            .with_code("ResourceNumberLimitExceededException"));
    }
    let partition_keys = table["PartitionKeys"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut names = std::collections::BTreeSet::new();
    indexes
        .iter()
        .map(|index| {
            let name = name_of(index, "IndexName")?;
            if !names.insert(name.clone()) {
                return Err(crate::exists(&format!("Index {name}")));
            }
            let wanted = index["Keys"].as_array().cloned().unwrap_or_default();
            if wanted.is_empty() {
                return Err(invalid("An index needs Keys."));
            }
            let keys = wanted
                .iter()
                .map(|k| {
                    let k = k.as_str().unwrap_or_default();
                    partition_keys
                        .iter()
                        .find(|p| text(p, "Name").eq_ignore_ascii_case(k))
                        .map(|p| json!({"Name": p["Name"], "Type": p["Type"]}))
                        .ok_or_else(|| invalid(format!("Index key {k} is not a partition key.")))
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json!({"IndexName": name, "Keys": keys, "IndexStatus": "ACTIVE"}))
        })
        .collect()
}

impl Glue {
    pub(crate) fn save_indexes(
        &self,
        ctx: &RequestContext,
        db: &str,
        table: &str,
        indexes: &[Value],
    ) -> Result<(), CloudError> {
        for i in indexes {
            let id = format!("{db}/{table}/{}", text(i, "IndexName"));
            self.put(&ctx.sandbox, &key(ctx, INDEX, &id), i)?;
        }
        Ok(())
    }

    fn table_of(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let db = name_of(body, "DatabaseName")?;
        self.table(ctx, &db, &name_of(body, "TableName")?)
    }

    fn indexes(&self, ctx: &RequestContext, op: &str, body: &Value) -> Result<Value, CloudError> {
        let table = self.table_of(ctx, body)?;
        let (db, name) = (text(&table, "DatabaseName"), text(&table, "Name"));
        let prefix = format!("{db}/{name}/");
        let mut all = self.values(ctx, INDEX, &prefix);
        match op {
            "GetPartitionIndexes" => page(body, "PartitionIndexDescriptorList", all),
            "CreatePartitionIndex" => {
                let wanted = &body["PartitionIndex"];
                let new = name_of(wanted, "IndexName")?;
                if all.iter().any(|i| i["IndexName"] == new.as_str()) {
                    return Err(crate::exists(&format!("Index {new}")));
                }
                // The existing ones count towards the limit.
                all.iter_mut().for_each(|i| {
                    let keys: Vec<Value> = i["Keys"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|k| k["Name"].clone())
                        .collect();
                    i["Keys"] = json!(keys);
                });
                all.push(wanted.clone());
                let checked = check_indexes(&table, &all)?;
                self.save_indexes(ctx, db, name, &checked)?;
                Ok(json!({}))
            }
            _ => {
                let gone = name_of(body, "IndexName")?;
                if !all.iter().any(|i| i["IndexName"] == gone.as_str()) {
                    return Err(missing(&format!("Index {gone}")));
                }
                self.delete(ctx, INDEX, &format!("{prefix}{gone}"));
                Ok(json!({}))
            }
        }
    }

    fn function_out(&self, ctx: &RequestContext, db: &str, input: &Value) -> Value {
        let mut f = json!({
            "DatabaseName": db, "CreateTime": self.now(), "CatalogId": location(ctx).0,
        });
        copy(input, &mut f, &FUNCTION_MEMBERS);
        f["FunctionName"] = json!(text(input, "FunctionName").to_lowercase());
        f
    }

    fn functions(&self, ctx: &RequestContext, op: &str, body: &Value) -> Result<Value, CloudError> {
        if op == "GetUserDefinedFunctions" {
            let prefix = match body["DatabaseName"].as_str() {
                Some(_) => {
                    let db = name_of(body, "DatabaseName")?;
                    self.database(ctx, &db)?;
                    format!("{db}/")
                }
                None => String::new(),
            };
            let pattern = text(body, "Pattern");
            let mut found = Vec::new();
            for f in self.values(ctx, FUNCTION, &prefix) {
                let keep = pattern.is_empty() || name_matches(pattern, text(&f, "FunctionName"))?;
                if keep
                    && body["FunctionType"]
                        .as_str()
                        .is_none_or(|t| f["FunctionType"] == t)
                {
                    found.push(f);
                }
            }
            return page(body, "UserDefinedFunctions", found);
        }
        let db = name_of(body, "DatabaseName")?;
        self.database(ctx, &db)?;
        if op == "CreateUserDefinedFunction" {
            let input = &body["FunctionInput"];
            let name = name_of(input, "FunctionName")?;
            let f = self.function_out(ctx, &db, input);
            let what = format!("Function {name}");
            self.insert(ctx, FUNCTION, &format!("{db}/{name}"), &f, &what)?;
            return Ok(json!({}));
        }
        let name = name_of(body, "FunctionName")?;
        let id = format!("{db}/{name}");
        let old = self.get(ctx, FUNCTION, &id, &format!("Function {name}"))?;
        match op {
            "GetUserDefinedFunction" => Ok(json!({ "UserDefinedFunction": old })),
            "UpdateUserDefinedFunction" => {
                let input = &body["FunctionInput"];
                let new = name_of(input, "FunctionName")?;
                let mut f = self.function_out(ctx, &db, input);
                f["CreateTime"] = old["CreateTime"].clone();
                if new == name {
                    self.put(&ctx.sandbox, &key(ctx, FUNCTION, &id), &f)?;
                } else {
                    let what = format!("Function {new}");
                    self.insert(ctx, FUNCTION, &format!("{db}/{new}"), &f, &what)?;
                    self.delete(ctx, FUNCTION, &id);
                }
                Ok(json!({}))
            }
            _ => {
                self.delete(ctx, FUNCTION, &id);
                Ok(json!({}))
            }
        }
    }

    /// Column statistics of a table, or of one of its partitions.
    fn statistics(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let table = self.table_of(ctx, body)?;
        let (db, name) = (text(&table, "DatabaseName"), text(&table, "Name"));
        let (kind, prefix) = if op.ends_with("ForPartition") {
            let (id, values) = Self::partition_id(&table, &body["PartitionValues"])?;
            self.get(ctx, PARTITION, &id, "Partition")?;
            let joined = values.join(&VALUE.to_string());
            (PARTITION_STATS, format!("{db}/{name}/{joined}/"))
        } else {
            (COLUMN_STATS, format!("{db}/{name}/"))
        };
        let columns: Vec<String> = table["StorageDescriptor"]["Columns"]
            .as_array()
            .into_iter()
            .chain(table["PartitionKeys"].as_array())
            .flatten()
            .map(|c| text(c, "Name").to_lowercase())
            .collect();
        let no_column = |column: &str| missing(&format!("Column {column}"));
        let detail = |e: CloudError| json!({"ErrorCode": e.code, "ErrorMessage": e.message});
        if op.starts_with("Update") {
            let list = body["ColumnStatisticsList"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if list.is_empty() || list.len() > 25 {
                return Err(invalid("ColumnStatisticsList holds 1 to 25 columns."));
            }
            let mut errors = Vec::new();
            for s in list {
                let column = text(&s, "ColumnName").to_lowercase();
                if !columns.contains(&column) {
                    errors
                        .push(json!({"ColumnStatistics": s, "Error": detail(no_column(&column))}));
                    continue;
                }
                self.put(
                    &ctx.sandbox,
                    &key(ctx, kind, &format!("{prefix}{column}")),
                    &s,
                )?;
            }
            return Ok(json!({ "Errors": errors }));
        }
        if op.starts_with("Delete") {
            let column = text(body, "ColumnName").to_lowercase();
            let id = format!("{prefix}{column}");
            self.get(ctx, kind, &id, &format!("Statistics for column {column}"))?;
            self.delete(ctx, kind, &id);
            return Ok(json!({}));
        }
        let (mut found, mut errors) = (Vec::new(), Vec::new());
        for column in body["ColumnNames"].as_array().into_iter().flatten() {
            let column = column.as_str().unwrap_or_default().to_lowercase();
            let what = format!("Statistics for column {column}");
            let got = if columns.contains(&column) {
                self.get(ctx, kind, &format!("{prefix}{column}"), &what)
            } else {
                Err(no_column(&column))
            };
            match got {
                Ok(s) => found.push(s),
                Err(e) => errors.push(json!({"ColumnName": column, "Error": detail(e)})),
            }
        }
        Ok(json!({"ColumnStatisticsList": found, "Errors": errors}))
    }

    fn resource_policy(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let catalog = Self::arn(ctx, "catalog");
        if body["ResourceArn"].as_str().is_some_and(|a| a != catalog) {
            return Err(invalid(
                "MCLE keeps a resource policy for the catalog only.",
            ));
        }
        let existing = self.get(ctx, POLICY, "catalog", "Resource policy");
        let condition = body["PolicyHashCondition"].as_str();
        if let (Some(want), Ok(old)) = (condition, &existing) {
            if old["PolicyHash"] != want {
                return Err(CloudError::invalid("The policy hash does not match.")
                    .with_code("ConditionCheckFailureException"));
            }
        }
        match op {
            "GetResourcePolicy" => existing,
            "DeleteResourcePolicy" => {
                existing?;
                self.delete(ctx, POLICY, "catalog");
                Ok(json!({}))
            }
            _ => {
                let policy = text(body, "PolicyInJson");
                if serde_json::from_str::<Value>(policy).is_err() {
                    return Err(invalid("PolicyInJson is not JSON."));
                }
                match (text(body, "PolicyExistsCondition"), existing.is_ok()) {
                    ("MUST_EXIST", false) => return Err(missing("Resource policy")),
                    ("NOT_EXIST", true) => {
                        return Err(CloudError::invalid("A resource policy already exists.")
                            .with_code("ConditionCheckFailureException"))
                    }
                    _ => {}
                }
                let now = self.now();
                let hash = self.host.ids.uuid().to_string();
                let created = existing
                    .as_ref()
                    .map_or_else(|_| json!(now), |p| p["CreateTime"].clone());
                let record = json!({
                    "PolicyInJson": policy, "PolicyHash": hash,
                    "CreateTime": created, "UpdateTime": now,
                });
                self.put(&ctx.sandbox, &key(ctx, POLICY, "catalog"), &record)?;
                Ok(json!({ "PolicyHash": hash }))
            }
        }
    }

    fn extra_catalogs(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let (account, _) = location(ctx);
        let view = |name: &str, input: &Value| {
            let mut c = json!({
                "CatalogId": format!("{account}:{name}"), "Name": name,
                "ResourceArn": Self::arn(ctx, &format!("catalog/{name}")),
                "CreateTime": self.now(), "UpdateTime": self.now(),
            });
            copy(
                input,
                &mut c,
                &[
                    "Description",
                    "FederatedCatalog",
                    "Parameters",
                    "TargetRedshiftCatalog",
                    "CatalogProperties",
                    "CreateTableDefaultPermissions",
                    "CreateDatabaseDefaultPermissions",
                    "AllowFullTableExternalDataAccess",
                ],
            );
            c
        };
        if op == "GetCatalogs" {
            if !body["ParentCatalogId"].is_null() {
                return Err(invalid("MCLE does not nest catalogs."));
            }
            return page(body, "CatalogList", self.values(ctx, EXTRA_CATALOG, ""));
        }
        if op == "CreateCatalog" {
            let name = name_of(body, "Name")?;
            let c = view(&name, &body["CatalogInput"]);
            self.insert(ctx, EXTRA_CATALOG, &name, &c, &format!("Catalog {name}"))?;
            return Ok(json!({}));
        }
        let id = text(body, "CatalogId");
        let name = id.rsplit(':').next().unwrap_or(id).to_lowercase();
        let c = self.get(ctx, EXTRA_CATALOG, &name, &format!("Catalog {id}"))?;
        if op == "DeleteCatalog" {
            self.delete(ctx, EXTRA_CATALOG, &name);
            return Ok(json!({}));
        }
        Ok(json!({ "Catalog": c }))
    }

    fn batch_update_partition(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let table = self.table_of(ctx, body)?;
        let entries = body["Entries"].as_array().cloned().unwrap_or_default();
        if entries.is_empty() || entries.len() > 100 {
            return Err(invalid("Entries holds 1 to 100 partitions."));
        }
        let errors: Vec<Value> = entries
            .iter()
            .filter_map(|entry| {
                let e = self.update_partition(ctx, &table, entry).err()?;
                Some(json!({
                    "PartitionValueList": entry["PartitionValueList"],
                    "ErrorDetail": {"ErrorCode": e.code, "ErrorMessage": e.message},
                }))
            })
            .collect();
        Ok(json!({ "Errors": errors }))
    }

    pub(crate) fn catalog_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        match op {
            "GetPartitionIndexes" | "CreatePartitionIndex" | "DeletePartitionIndex" => {
                self.indexes(ctx, op, body)
            }
            "CreateUserDefinedFunction"
            | "GetUserDefinedFunction"
            | "GetUserDefinedFunctions"
            | "UpdateUserDefinedFunction"
            | "DeleteUserDefinedFunction" => self.functions(ctx, op, body),
            "GetColumnStatisticsForTable"
            | "UpdateColumnStatisticsForTable"
            | "DeleteColumnStatisticsForTable"
            | "GetColumnStatisticsForPartition"
            | "UpdateColumnStatisticsForPartition"
            | "DeleteColumnStatisticsForPartition" => self.statistics(ctx, op, body),
            "BatchUpdatePartition" => self.batch_update_partition(ctx, body),
            "GetResourcePolicy" | "PutResourcePolicy" | "DeleteResourcePolicy" => {
                self.resource_policy(ctx, op, body)
            }
            "CreateCatalog" | "GetCatalog" | "GetCatalogs" | "DeleteCatalog" => {
                self.extra_catalogs(ctx, op, body)
            }
            // The databases Athena shows are this catalog's, so there is nothing to move.
            "ImportCatalogToGlue" => Ok(json!({})),
            "GetCatalogImportStatus" => Ok(json!({"ImportStatus": {"ImportCompleted": true}})),
            name => Err(CloudError::not_implemented("glue", name)),
        }
    }
}
