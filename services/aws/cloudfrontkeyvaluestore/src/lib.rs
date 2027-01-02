#![forbid(unsafe_code)]
//! The data plane of CloudFront KeyValueStore. The stores themselves are made through the
//! CloudFront control plane; their keys are kept here, where CloudFront Functions read them.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{
    error::ErrorKind, CloudAdapter, CloudError, CrudRecord, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

/// Record types shared with the CloudFront facade.
const STORE: &str = "key-value-store";
const DATA: &str = "key-value-store-data";

const MAX_KEY: usize = 512;
const MAX_VALUE: usize = 1024;
const MAX_TOTAL: usize = 5 * 1024 * 1024;
const MAX_BATCH_KEYS: usize = 50;
const MAX_BATCH_BYTES: usize = 3 * 1024 * 1024;
const PAGE: usize = 50;

// A write reads the items, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub struct KeyValues {
    host: Host,
    crud: CrudEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(KeyValues {
        host: host.clone(),
        crud: CrudEngine::new(host),
    })
}

fn err(kind: ErrorKind, status: u16, code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg)
        .with_code(code)
        .with_status(status)
}

fn invalid(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::InvalidArgument, 400, "ValidationException", msg)
}

fn missing(what: &str) -> CloudError {
    err(ErrorKind::NotFound, 404, "ResourceNotFoundException", what)
}

struct Data {
    rec: CrudRecord,
    items: Map<String, Value>,
}

fn total(items: &Map<String, Value>) -> usize {
    items
        .iter()
        .map(|(k, v)| k.len() + v.as_str().map_or(0, str::len))
        .sum()
}

fn check_pair(key: &str, value: &str) -> Result<(), CloudError> {
    if key.is_empty() || key.len() > MAX_KEY {
        return Err(invalid(format!("A key is 1 to {MAX_KEY} bytes.")));
    }
    if value.is_empty() || value.len() > MAX_VALUE {
        return Err(invalid(format!("A value is 1 to {MAX_VALUE} bytes.")));
    }
    Ok(())
}

impl KeyValues {
    fn now(&self) -> i64 {
        self.host.clock.now().unix_timestamp()
    }

    /// The data of the store `arn` names, made on first use.
    fn data(&self, ctx: &RequestContext, arn: &str) -> Result<Data, CloudError> {
        let account = arn.split(':').nth(4).unwrap_or_default().to_string();
        // A signed caller reaches only its own account's stores.
        let foreign = ctx.principal.access_key.is_some()
            && matches!(&ctx.scope, Scope::Aws { account: own, .. } if *own != account);
        let found = !foreign
            && self
                .crud
                .list(&ctx.sandbox, STORE, &account)
                .iter()
                .any(|r| r.body["ARN"] == arn);
        if !found {
            return Err(missing("The key value store was not found."));
        }
        let key = format!("{account}/{}", arn.rsplit('/').next().unwrap_or_default());
        let rec = match self.crud.get(&ctx.sandbox, DATA, &key) {
            Some(r) => r,
            None => {
                let body = json!({
                    "ETag": self.host.ids.uuid().simple().to_string(),
                    "Items": {},
                    "LastModified": self.now(),
                });
                let t = CrudTarget {
                    id: key.clone(),
                    name: key.clone(),
                    parent: account,
                };
                self.crud
                    .create(&ctx.sandbox, DATA, &t, body)?
                    .ok_or_else(|| CloudError::internal("key value data was not stored"))?
            }
        };
        let items = rec.body["Items"].as_object().cloned().unwrap_or_default();
        Ok(Data { rec, items })
    }

    /// Writes the items under a new ETag, if the caller's matches the current one.
    fn write(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        data: Data,
        change: impl FnOnce(&mut Map<String, Value>) -> Result<(), CloudError>,
    ) -> Result<OpOutput, CloudError> {
        let sent = input
            .header("if-match")
            .ok_or_else(|| invalid("If-Match is required."))?;
        if data.rec.body["ETag"] != sent {
            return Err(err(
                ErrorKind::Conflict,
                409,
                "ConflictException",
                "Pre-Condition failed",
            ));
        }
        let mut items = data.items;
        change(&mut items)?;
        if total(&items) > MAX_TOTAL {
            return Err(err(
                ErrorKind::InvalidArgument,
                402,
                "ServiceQuotaExceededException",
                "The key value store would exceed its size limit of 5 MB.",
            ));
        }
        let etag = self.host.ids.uuid().simple().to_string();
        let out = OpOutput::json(json!({
            "ItemCount": items.len(), "TotalSizeInBytes": total(&items),
        }))
        .with_header("ETag", etag.clone());
        let mut body = data.rec.body.clone();
        body["ETag"] = json!(etag);
        body["Items"] = Value::Object(items);
        body["LastModified"] = json!(self.now());
        self.crud.replace(&ctx.sandbox, data.rec, body)?;
        Ok(out)
    }

    fn list_keys(input: &OpInput, data: &Data) -> Result<OpOutput, CloudError> {
        let max = match input.query("MaxResults") {
            None => PAGE,
            Some(v) => v
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=PAGE).contains(n))
                .ok_or_else(|| invalid(format!("MaxResults is 1 to {PAGE}.")))?,
        };
        let after = input.query("NextToken").unwrap_or_default();
        let mut keys: Vec<&String> = data.items.keys().filter(|k| k.as_str() > after).collect();
        keys.sort();
        let more = keys.len() > max;
        keys.truncate(max);
        let items: Vec<Value> = keys
            .iter()
            .map(|k| json!({ "Key": k, "Value": data.items[k.as_str()] }))
            .collect();
        let mut out = json!({ "Items": items });
        if let (true, Some(last)) = (more, keys.last()) {
            out["NextToken"] = json!(last);
        }
        Ok(OpOutput::json(out))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for KeyValues {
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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let name = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?
            .name;
        let arn = input.param("KvsARN").unwrap_or_default().to_string();
        let data = self.data(ctx, &arn)?;
        let key = input.param("Key").unwrap_or_default().to_string();
        match name {
            "DescribeKeyValueStore" => Ok(OpOutput::json(json!({
                "ItemCount": data.items.len(),
                "TotalSizeInBytes": total(&data.items),
                "KvsARN": arn,
                "Created": data.rec.created.unix_timestamp(),
                "LastModified": data.rec.body["LastModified"],
                "Status": "READY",
            }))
            .with_header("ETag", data.rec.body["ETag"].as_str().unwrap_or_default())),
            "ListKeys" => Self::list_keys(&input, &data),
            "GetKey" => {
                let value = data
                    .items
                    .get(&key)
                    .ok_or_else(|| missing("The key was not found."))?;
                Ok(OpOutput::json(json!({
                    "Key": key, "Value": value,
                    "ItemCount": data.items.len(), "TotalSizeInBytes": total(&data.items),
                })))
            }
            "PutKey" => {
                let value = input.body_str("Value").unwrap_or_default().to_string();
                check_pair(&key, &value)?;
                self.write(ctx, &input, data, |items| {
                    items.insert(key, Value::String(value));
                    Ok(())
                })
            }
            "DeleteKey" => self.write(ctx, &input, data, |items| {
                items.remove(&key);
                Ok(())
            }),
            "UpdateKeys" => {
                let list = |k: &str| input.body[k].as_array().cloned().unwrap_or_default();
                let (puts, deletes) = (list("Puts"), list("Deletes"));
                if puts.len() + deletes.len() > MAX_BATCH_KEYS {
                    return Err(invalid(format!(
                        "One request changes at most {MAX_BATCH_KEYS} keys."
                    )));
                }
                if input.raw.len() > MAX_BATCH_BYTES {
                    return Err(invalid("One request is at most 3 MB."));
                }
                self.write(ctx, &input, data, |items| {
                    for d in &deletes {
                        items.remove(d["Key"].as_str().unwrap_or_default());
                    }
                    for p in &puts {
                        let k = p["Key"].as_str().unwrap_or_default();
                        let v = p["Value"].as_str().unwrap_or_default();
                        check_pair(k, v)?;
                        items.insert(k.to_string(), json!(v));
                    }
                    Ok(())
                })
            }
            other => Err(CloudError::not_implemented(
                "cloudfrontkeyvaluestore",
                other,
            )),
        }
    }
}
