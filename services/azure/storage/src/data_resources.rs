//! `Queue_*` and `Table_*` of the resource provider. They act on the queues and tables the
//! data plane serves, so there is no separate ARM record.

use mcle_cloud_azure::shaper::arm_id;
use mcle_cloud_azure::storage_keys;
use mcle_engine_kvdoc::{Change, Key, KvdocEngine, Record, Write};
use mcle_engine_queue::{Config, QueueEngine};
use mcle_sdk::{CloudError, Host, OpInput, OpOutput, SandboxId};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub struct DataResources {
    queues: QueueEngine,
    tables: KvdocEngine,
}

fn missing(what: &str, name: &str) -> CloudError {
    CloudError::not_found(format!("The specified {what} {name} was not found."))
        .with_code("ResourceNotFound")
}

fn invalid(name: &str) -> CloudError {
    CloudError::invalid(format!("The specified resource name {name} is not valid."))
        .with_code("InvalidResourceName")
}

fn valid_queue(n: &str) -> bool {
    (3..=63).contains(&n.len())
        && !n.starts_with('-')
        && !n.ends_with('-')
        && !n.contains("--")
        && n.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

fn valid_table(n: &str) -> bool {
    (3..=63).contains(&n.len())
        && n.starts_with(|c: char| c.is_ascii_alphabetic())
        && n.bytes().all(|c| c.is_ascii_alphanumeric())
}

impl DataResources {
    pub fn new(host: &Host) -> Self {
        DataResources {
            queues: QueueEngine::new(host),
            tables: KvdocEngine::new(host),
        }
    }

    fn queue_body(&self, sb: &SandboxId, scope: &str, account: &str, name: &str) -> Option<Value> {
        let config = self
            .queues
            .config(sb, &storage_keys::queue(account, name))?;
        Some(
            json!({"id": format!("{scope}/queueServices/default/queues/{name}"), "name": name,
            "type": "Microsoft.Storage/storageAccounts/queueServices/queues",
            "properties": {"metadata": config.meta["metadata"]}}),
        )
    }

    fn table_record(&self, sb: &SandboxId, account: &str, name: &str) -> Option<Record> {
        let key = Key::S(name.to_ascii_lowercase());
        self.tables
            .get(sb, &storage_keys::table_registry(account), &key, None)
    }

    fn table_body(scope: &str, record: &Record) -> Value {
        let name = record.doc["TableName"].as_str().unwrap_or_default();
        json!({"id": format!("{scope}/tableServices/default/tables/{name}"), "name": name,
            "type": "Microsoft.Storage/storageAccounts/tableServices/tables",
            "properties": {"tableName": name}})
    }

    pub fn queue(
        &self,
        sb: &SandboxId,
        op: &str,
        scope: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let account = &scope
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let path = arm_id(&input.path);
        let name = path.rsplit('/').next().unwrap_or_default();
        let key = storage_keys::queue(account, name);
        let metadata = &input.body["properties"]["metadata"];
        let metadata = if metadata.is_object() {
            metadata.clone()
        } else {
            json!({})
        };
        let body = || {
            self.queue_body(sb, scope, account, name)
                .map(OpOutput::json)
                .ok_or_else(|| missing("queue", name))
        };
        match op {
            "Queue_List" => {
                let prefix = storage_keys::queue(account, "");
                let all: Vec<Value> = self
                    .queues
                    .list(sb, &prefix)
                    .iter()
                    .filter_map(|(k, _)| {
                        self.queue_body(sb, scope, account, k.strip_prefix(&prefix)?)
                    })
                    .collect();
                Ok(OpOutput::json(json!({"value": all})))
            }
            "Queue_Create" => {
                if !valid_queue(name) {
                    return Err(invalid(name));
                }
                let config = Config {
                    visibility: 0,
                    // Messages expire by their own time-to-live.
                    retention: 3_153_600_000,
                    meta: json!({"metadata": metadata, "acl": []}),
                    ..Config::default()
                };
                self.queues
                    .create(sb, &key, config)
                    .map_err(|e| CloudError::internal(format!("{e:?}")))?;
                body()
            }
            "Queue_Update" => {
                self.queues
                    .configure(sb, &key, |c| c.meta["metadata"] = metadata)
                    .map_err(|_| missing("queue", name))?;
                body()
            }
            "Queue_Delete" => {
                self.queues.remove(sb, &key);
                Ok(OpOutput::empty(204))
            }
            _ => body(),
        }
    }

    pub fn table(
        &self,
        sb: &SandboxId,
        op: &str,
        scope: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let account = &scope
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let path = arm_id(&input.path);
        let name = path.rsplit('/').next().unwrap_or_default();
        let registry = storage_keys::table_registry(account);
        let existing = self.table_record(sb, account, name);
        match op {
            "Table_List" => {
                let all: Vec<Value> = self
                    .tables
                    .all(sb, &registry)
                    .iter()
                    .map(|r| Self::table_body(scope, r))
                    .collect();
                return Ok(OpOutput::json(json!({"value": all})));
            }
            "Table_Create" if existing.is_none() => {
                if !valid_table(name) {
                    return Err(invalid(name));
                }
                self.write_table(sb, &registry, name, Some(json!({"TableName": name})))?;
                self.tables
                    .drop_container(sb, &storage_keys::table(account, name));
            }
            "Table_Delete" => {
                if existing.is_some() {
                    self.write_table(sb, &registry, name, None)?;
                    self.tables
                        .drop_container(sb, &storage_keys::table(account, name));
                }
                return Ok(OpOutput::empty(204));
            }
            _ => {}
        }
        self.table_record(sb, account, name)
            .map(|r| OpOutput::json(Self::table_body(scope, &r)))
            .ok_or_else(|| missing("table", name))
    }

    fn write_table(
        &self,
        sb: &SandboxId,
        registry: &str,
        name: &str,
        doc: Option<Value>,
    ) -> Result<(), CloudError> {
        let write = Write {
            container: registry.to_string(),
            pk: Key::S(name.to_ascii_lowercase()),
            sk: None,
            decide: Box::new(move |_: Option<&Record>| {
                Ok::<_, CloudError>(match &doc {
                    Some(doc) => Change::Put {
                        doc: doc.clone(),
                        index: BTreeMap::new(),
                        expires: None,
                    },
                    None => Change::Delete,
                })
            }),
        };
        self.tables
            .write(sb, vec![write])
            .map(drop)
            .map_err(|e| CloudError::internal(format!("table write failed: {e:?}")))
    }
}
