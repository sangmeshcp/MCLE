//! Table buckets, namespaces, tables and their configurations and tags.

use crate::{bad, conflict, missing, page, pick, tags, text, Place, S3Tables};
use mcle_sdk::{CloudError, OpInput, Store};
use serde_json::{json, Map, Value};

const BUCKET: [&str; 6] = [
    "arn",
    "name",
    "ownerAccountId",
    "createdAt",
    "tableBucketId",
    "type",
];

fn valid_bucket(name: &str) -> Result<(), CloudError> {
    let edge = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    let ok = (3..=63).contains(&name.len())
        && name.chars().all(|c| edge(c) || c == '-')
        && name.starts_with(edge)
        && name.ends_with(edge)
        && !name.starts_with("xn--")
        && !name.starts_with("aws")
        && !name.starts_with("sthree-")
        && !name.ends_with("-s3alias")
        && !name.ends_with("--ol-s3");
    ok.then_some(())
        .ok_or_else(|| bad("The specified bucket name is not valid"))
}

/// A namespace's or a table's name.
fn valid_name(what: &str, name: &str) -> Result<(), CloudError> {
    let edge = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    let ok = (1..=255).contains(&name.len())
        && name.chars().all(|c| edge(c) || c == '_')
        && name.starts_with(edge)
        && name.ends_with(edge)
        && !name.starts_with("aws");
    ok.then_some(())
        .ok_or_else(|| bad(format!("The specified {what} name is not valid")))
}

fn encryption(v: &Value) -> Result<Value, CloudError> {
    match (text(&v["sseAlgorithm"]), v["kmsKeyArn"].as_str()) {
        ("AES256", None) | ("aws:kms", Some(_)) => Ok(v.clone()),
        _ => Err(bad("sseAlgorithm is AES256, or aws:kms with a kmsKeyArn")),
    }
}

fn default_encryption() -> Value {
    json!({"sseAlgorithm": "AES256"})
}

fn standard_storage(v: &Value) -> Result<(), CloudError> {
    match v["storageClass"].as_str() {
        None | Some("STANDARD") => Ok(()),
        _ => Err(bad("MCLE supports only the STANDARD storage class")),
    }
}

fn param<'a>(input: &'a OpInput, name: &str) -> &'a str {
    input.param(name).unwrap_or_default()
}

/// The maintenance configurations a table has unless changed.
fn table_maintenance() -> Value {
    json!({
        "icebergCompaction": {"status": "enabled",
            "settings": {"icebergCompaction": {"targetFileSizeMB": 512}}},
        "icebergSnapshotManagement": {"status": "enabled",
            "settings": {"icebergSnapshotManagement":
                {"minSnapshotsToKeep": 1, "maxSnapshotAgeHours": 120}}},
    })
}

fn bucket_maintenance() -> Value {
    json!({
        "icebergUnreferencedFileRemoval": {"status": "enabled",
            "settings": {"icebergUnreferencedFileRemoval":
                {"unreferencedDays": 3, "nonCurrentDays": 10}}},
    })
}

/// `record`'s configuration with the one of `kind` replaced by `value`.
fn maintained(
    record: &mut Value,
    defaults: Value,
    kind: &str,
    value: &Value,
) -> Result<(), CloudError> {
    let mut all = match record["_maintenance"].is_null() {
        true => defaults,
        false => record["_maintenance"].clone(),
    };
    let Some(current) = all.get(kind).cloned() else {
        return Err(bad(format!(
            "{kind} is not a maintenance type of this resource"
        )));
    };
    let status = value["status"].as_str().unwrap_or("enabled");
    if status != "enabled" && status != "disabled" {
        return Err(bad("status must be enabled or disabled"));
    }
    let mut next = current;
    next["status"] = json!(status);
    if !value["settings"].is_null() {
        let Some(given) = value["settings"][kind].as_object() else {
            return Err(bad(format!("settings must be those of {kind}")));
        };
        for (k, v) in given {
            next["settings"][kind][k] = v.clone();
        }
    }
    all[kind] = next;
    record["_maintenance"] = all;
    Ok(())
}

impl S3Tables {
    /// The bucket an ARN names: its name, key and record.
    fn bucket(&self, place: &Place, arn: &str) -> Result<(String, String, Value), CloudError> {
        let name = arn.strip_prefix(&place.arn("")).unwrap_or_default();
        let key = place.key(name);
        match self.buckets.get(&place.sb, &key) {
            Some(b) if !name.is_empty() && !name.contains('/') => Ok((name.to_string(), key, b)),
            _ => Err(missing("The specified table bucket does not exist")),
        }
    }

    fn bucket_of(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<(String, String, Value), CloudError> {
        self.bucket(place, param(input, "tableBucketARN"))
    }

    fn namespace(
        &self,
        place: &Place,
        bucket: &str,
        name: &str,
    ) -> Result<(String, Value), CloudError> {
        let key = place.key(&format!("{bucket}/{name}"));
        match self.namespaces.get(&place.sb, &key) {
            Some(n) => Ok((key, n)),
            None => Err(missing("The specified namespace does not exist")),
        }
    }

    /// The table the path names.
    fn table(&self, place: &Place, input: &OpInput) -> Result<(String, Value), CloudError> {
        let (bucket, ..) = self.bucket_of(place, input)?;
        self.named_table(
            place,
            &bucket,
            param(input, "namespace"),
            param(input, "name"),
        )
    }

    fn named_table(
        &self,
        place: &Place,
        bucket: &str,
        namespace: &str,
        name: &str,
    ) -> Result<(String, Value), CloudError> {
        let key = place.key(&format!("{bucket}/{namespace}/{name}"));
        match self.tables.get(&place.sb, &key) {
            Some(t) => Ok((key, t)),
            None => Err(missing("The specified table does not exist")),
        }
    }

    fn token(&self) -> String {
        self.host.ids.alnum(20)
    }

    pub(crate) fn create_bucket(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let b = &input.body;
        let name = text(&b["name"]);
        valid_bucket(name)?;
        standard_storage(&b["storageClassConfiguration"])?;
        let encrypted = match b["encryptionConfiguration"].is_null() {
            true => default_encryption(),
            false => encryption(&b["encryptionConfiguration"])?,
        };
        let tags = tags(&b["tags"], Map::new())?;
        let _guard = self.lock();
        let key = place.key(name);
        if self.buckets.get(&place.sb, &key).is_some() {
            return Err(conflict("The table bucket already exists"));
        }
        let arn = place.arn(name);
        let record = json!({
            "arn": arn, "name": name, "ownerAccountId": place.account,
            "createdAt": self.now(), "tableBucketId": self.host.ids.uuid().to_string(),
            "type": "customer", "_encryption": encrypted, "_tags": tags,
        });
        self.buckets.put(&place.sb, &key, &record)?;
        Ok(json!({ "arn": arn }))
    }

    pub(crate) fn get_bucket(&self, place: &Place, input: &OpInput) -> Result<Value, CloudError> {
        Ok(pick(&self.bucket_of(place, input)?.2, &BUCKET))
    }

    pub(crate) fn list_buckets(&self, place: &Place, input: &OpInput) -> Result<Value, CloudError> {
        // MCLE has no buckets that AWS manages.
        let managed = input.query("type") == Some("aws");
        let items = self
            .buckets
            .list(&place.sb, &place.key(""))
            .into_iter()
            .filter(|_| !managed)
            .map(|(k, b)| (k, pick(&b, &BUCKET)))
            .collect();
        page(input, "maxBuckets", "tableBuckets", items)
    }

    pub(crate) fn delete_bucket(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (_, key, _) = self.bucket_of(place, input)?;
        if !self
            .namespaces
            .list(&place.sb, &format!("{key}/"))
            .is_empty()
        {
            return Err(conflict("The table bucket is not empty"));
        }
        self.buckets.delete(&place.sb, &key);
        Ok(json!({}))
    }

    pub(crate) fn get_bucket_encryption(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (.., bucket) = self.bucket_of(place, input)?;
        Ok(json!({"encryptionConfiguration": bucket["_encryption"]}))
    }

    pub(crate) fn put_bucket_encryption(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let value = encryption(&input.body["encryptionConfiguration"])?;
        let _guard = self.lock();
        let (_, key, mut bucket) = self.bucket_of(place, input)?;
        bucket["_encryption"] = value;
        self.buckets.put(&place.sb, &key, &bucket)?;
        Ok(json!({}))
    }

    pub(crate) fn delete_bucket_encryption(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (_, key, mut bucket) = self.bucket_of(place, input)?;
        bucket["_encryption"] = default_encryption();
        self.buckets.put(&place.sb, &key, &bucket)?;
        Ok(json!({}))
    }

    pub(crate) fn get_bucket_maintenance(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (.., bucket) = self.bucket_of(place, input)?;
        let configuration = match bucket["_maintenance"].is_null() {
            true => bucket_maintenance(),
            false => bucket["_maintenance"].clone(),
        };
        Ok(json!({"tableBucketARN": bucket["arn"], "configuration": configuration}))
    }

    pub(crate) fn put_bucket_maintenance(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (_, key, mut bucket) = self.bucket_of(place, input)?;
        maintained(
            &mut bucket,
            bucket_maintenance(),
            param(input, "type"),
            &input.body["value"],
        )?;
        self.buckets.put(&place.sb, &key, &bucket)?;
        Ok(json!({}))
    }

    pub(crate) fn create_namespace(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let name = match input.body["namespace"].as_array().map(Vec::as_slice) {
            Some([one]) => text(one).to_string(),
            _ => return Err(bad("namespace holds exactly one name")),
        };
        valid_name("namespace", &name)?;
        let _guard = self.lock();
        let (bucket, _, record) = self.bucket_of(place, input)?;
        let key = place.key(&format!("{bucket}/{name}"));
        if self.namespaces.get(&place.sb, &key).is_some() {
            return Err(conflict("The namespace already exists"));
        }
        let namespace = json!({
            "namespace": [name], "createdAt": self.now(), "createdBy": place.account,
            "ownerAccountId": place.account, "namespaceId": self.host.ids.uuid().to_string(),
            "tableBucketId": record["tableBucketId"],
        });
        self.namespaces.put(&place.sb, &key, &namespace)?;
        Ok(json!({"tableBucketARN": record["arn"], "namespace": [name]}))
    }

    pub(crate) fn get_namespace(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (bucket, ..) = self.bucket_of(place, input)?;
        Ok(self.namespace(place, &bucket, param(input, "namespace"))?.1)
    }

    pub(crate) fn list_namespaces(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (_, key, _) = self.bucket_of(place, input)?;
        let items = self.namespaces.list(&place.sb, &format!("{key}/"));
        page(input, "maxNamespaces", "namespaces", items)
    }

    pub(crate) fn delete_namespace(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (bucket, ..) = self.bucket_of(place, input)?;
        let (key, _) = self.namespace(place, &bucket, param(input, "namespace"))?;
        if !self.tables.list(&place.sb, &format!("{key}/")).is_empty() {
            return Err(conflict("The namespace is not empty"));
        }
        self.namespaces.delete(&place.sb, &key);
        Ok(json!({}))
    }

    pub(crate) fn create_table(&self, place: &Place, input: &OpInput) -> Result<Value, CloudError> {
        let b = &input.body;
        let name = text(&b["name"]);
        valid_name("table", name)?;
        if b["format"] != "ICEBERG" {
            return Err(bad("format must be ICEBERG"));
        }
        if !b["metadata"].is_null() {
            return Err(bad(
                "MCLE writes no Iceberg metadata: create the table without `metadata`",
            ));
        }
        standard_storage(&b["storageClassConfiguration"])?;
        let tags = tags(&b["tags"], Map::new())?;
        let _guard = self.lock();
        let (bucket, _, record) = self.bucket_of(place, input)?;
        let namespace_name = param(input, "namespace");
        let (namespace_key, namespace) = self.namespace(place, &bucket, namespace_name)?;
        let key = format!("{namespace_key}/{name}");
        if self.tables.get(&place.sb, &key).is_some() {
            return Err(conflict("The table already exists"));
        }
        let encrypted = match b["encryptionConfiguration"].is_null() {
            true => record["_encryption"].clone(),
            false => encryption(&b["encryptionConfiguration"])?,
        };
        let id = self.host.ids.uuid().to_string();
        let arn = format!("{}/table/{id}", text(&record["arn"]));
        let token = self.token();
        let now = self.now();
        let warehouse = format!(
            "s3://{}--table-s3",
            self.host.ids.alnum(40).to_ascii_lowercase()
        );
        let table = json!({
            "name": name, "type": "customer", "tableARN": arn,
            "namespace": [namespace_name], "namespaceId": namespace["namespaceId"],
            "versionToken": token, "warehouseLocation": warehouse,
            "createdAt": now, "createdBy": place.account, "modifiedAt": now,
            "modifiedBy": place.account, "ownerAccountId": place.account,
            "format": "ICEBERG", "tableBucketId": record["tableBucketId"],
            "_encryption": encrypted, "_tags": tags,
        });
        self.tables.put(&place.sb, &key, &table)?;
        Ok(json!({"tableARN": arn, "versionToken": token}))
    }

    pub(crate) fn get_table(&self, place: &Place, input: &OpInput) -> Result<Value, CloudError> {
        let table = match input.query("tableArn") {
            Some(arn) => self
                .tables
                .list(&place.sb, &place.key(""))
                .into_iter()
                .map(|(_, t)| t)
                .find(|t| t["tableARN"] == arn)
                .ok_or_else(|| missing("The specified table does not exist"))?,
            None => {
                let query = |n| input.query(n).unwrap_or_default();
                let (bucket, ..) = self.bucket(place, query("tableBucketARN"))?;
                self.named_table(place, &bucket, query("namespace"), query("name"))?
                    .1
            }
        };
        let mut out = table;
        if let Some(all) = out.as_object_mut() {
            all.retain(|k, _| !k.starts_with('_'));
        }
        Ok(out)
    }

    pub(crate) fn list_tables(&self, place: &Place, input: &OpInput) -> Result<Value, CloudError> {
        let (bucket, key, _) = self.bucket_of(place, input)?;
        let under = match input.query("namespace") {
            Some(n) => format!("{}/", self.namespace(place, &bucket, n)?.0),
            None => format!("{key}/"),
        };
        let items = self
            .tables
            .list(&place.sb, &under)
            .into_iter()
            .map(|(k, t)| {
                let names = [
                    "namespace",
                    "name",
                    "type",
                    "tableARN",
                    "createdAt",
                    "modifiedAt",
                    "namespaceId",
                    "tableBucketId",
                ];
                (k, pick(&t, &names))
            })
            .collect();
        page(input, "maxTables", "tables", items)
    }

    /// The `versionToken` a change must match, where it sends one.
    fn check_token(table: &Value, given: Option<&str>) -> Result<(), CloudError> {
        match given {
            Some(t) if table["versionToken"] != t => {
                Err(conflict("The version token does not match"))
            }
            _ => Ok(()),
        }
    }

    pub(crate) fn rename_table(&self, place: &Place, input: &OpInput) -> Result<Value, CloudError> {
        let b = &input.body;
        let _guard = self.lock();
        let (key, mut table) = self.table(place, input)?;
        Self::check_token(&table, b["versionToken"].as_str())?;
        let (bucket, ..) = self.bucket_of(place, input)?;
        let namespace = b["newNamespaceName"]
            .as_str()
            .unwrap_or_else(|| param(input, "namespace"));
        let name = b["newName"]
            .as_str()
            .unwrap_or_else(|| param(input, "name"));
        valid_name("table", name)?;
        let (namespace_key, record) = self.namespace(place, &bucket, namespace)?;
        let renamed = format!("{namespace_key}/{name}");
        if renamed != key && self.tables.get(&place.sb, &renamed).is_some() {
            return Err(conflict("A table with that name already exists"));
        }
        table["name"] = json!(name);
        table["namespace"] = json!([namespace]);
        table["namespaceId"] = record["namespaceId"].clone();
        table["versionToken"] = json!(self.token());
        table["modifiedAt"] = json!(self.now());
        self.tables.delete(&place.sb, &key);
        self.tables.put(&place.sb, &renamed, &table)?;
        Ok(json!({}))
    }

    pub(crate) fn delete_table(&self, place: &Place, input: &OpInput) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (key, table) = self.table(place, input)?;
        Self::check_token(&table, input.query("versionToken"))?;
        self.tables.delete(&place.sb, &key);
        Ok(json!({}))
    }

    pub(crate) fn get_table_encryption(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (_, table) = self.table(place, input)?;
        Ok(json!({"encryptionConfiguration": table["_encryption"]}))
    }

    pub(crate) fn get_metadata_location(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (_, table) = self.table(place, input)?;
        Ok(pick(
            &table,
            &["versionToken", "metadataLocation", "warehouseLocation"],
        ))
    }

    pub(crate) fn update_metadata_location(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let b = &input.body;
        let location = text(&b["metadataLocation"]);
        let _guard = self.lock();
        let (key, mut table) = self.table(place, input)?;
        Self::check_token(&table, Some(text(&b["versionToken"])))?;
        if !location.starts_with(&format!("{}/", text(&table["warehouseLocation"]))) {
            return Err(bad(
                "metadataLocation must be inside the table's warehouse location",
            ));
        }
        table["metadataLocation"] = json!(location);
        table["versionToken"] = json!(self.token());
        table["modifiedAt"] = json!(self.now());
        self.tables.put(&place.sb, &key, &table)?;
        Ok(pick(
            &table,
            &[
                "name",
                "tableARN",
                "namespace",
                "versionToken",
                "metadataLocation",
            ],
        ))
    }

    pub(crate) fn get_table_maintenance(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (_, table) = self.table(place, input)?;
        let configuration = match table["_maintenance"].is_null() {
            true => table_maintenance(),
            false => table["_maintenance"].clone(),
        };
        Ok(json!({"tableARN": table["tableARN"], "configuration": configuration}))
    }

    pub(crate) fn put_table_maintenance(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (key, mut table) = self.table(place, input)?;
        maintained(
            &mut table,
            table_maintenance(),
            param(input, "type"),
            &input.body["value"],
        )?;
        self.tables.put(&place.sb, &key, &table)?;
        Ok(json!({}))
    }

    /// The store, key and record of the bucket or table a `resourceArn` names.
    fn tagged(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<(&Store<Value>, String, Value), CloudError> {
        let arn = param(input, "resourceArn");
        if !arn.contains("/table/") {
            let (_, key, bucket) = self.bucket(place, arn)?;
            return Ok((&self.buckets, key, bucket));
        }
        self.tables
            .list(&place.sb, &place.key(""))
            .into_iter()
            .find(|(_, t)| t["tableARN"] == arn)
            .map(|(k, t)| (&self.tables, k, t))
            .ok_or_else(|| missing("The specified resource does not exist"))
    }

    pub(crate) fn tag(&self, place: &Place, input: &OpInput) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (store, key, mut record) = self.tagged(place, input)?;
        let old = record["_tags"].as_object().cloned().unwrap_or_default();
        record["_tags"] = tags(&input.body["tags"], old)?;
        store.put(&place.sb, &key, &record)?;
        Ok(json!({}))
    }

    pub(crate) fn untag(&self, place: &Place, input: &OpInput) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (store, key, mut record) = self.tagged(place, input)?;
        if let Some(all) = record["_tags"].as_object_mut() {
            for (k, v) in &input.query {
                if k == "tagKeys" {
                    all.remove(v);
                }
            }
        }
        store.put(&place.sb, &key, &record)?;
        Ok(json!({}))
    }

    pub(crate) fn list_tags(&self, place: &Place, input: &OpInput) -> Result<Value, CloudError> {
        let (.., record) = self.tagged(place, input)?;
        Ok(json!({"tags": record["_tags"]}))
    }
}
