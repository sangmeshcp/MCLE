//! Event data stores. A deleted one can be restored for seven days.

use crate::{error, invalid, location, selectors, tag_list, tags_of, CloudTrail, Tags};
use mcle_sdk::{CloudError, RequestContext};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const MAX_STORES: usize = 10;
const RESTORE_SECONDS: f64 = 7.0 * 24.0 * 3600.0;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct EventDataStore {
    arn: String,
    name: String,
    selectors: Value,
    multi_region: bool,
    retention: u64,
    protected: bool,
    billing: String,
    kms: Option<String>,
    ingesting: bool,
    created: f64,
    updated: f64,
    deleted: Option<f64>,
    pub tags: Tags,
}

impl EventDataStore {
    fn status(&self) -> &'static str {
        match (self.deleted, self.ingesting) {
            (Some(_), _) => "PENDING_DELETION",
            (None, true) => "ENABLED",
            (None, false) => "STOPPED_INGESTION",
        }
    }
}

fn view(s: &EventDataStore) -> Value {
    let mut v = json!({
        "EventDataStoreArn": s.arn, "Name": s.name, "Status": s.status(),
        "AdvancedEventSelectors": s.selectors, "MultiRegionEnabled": s.multi_region,
        "OrganizationEnabled": false, "RetentionPeriod": s.retention,
        "TerminationProtectionEnabled": s.protected, "BillingMode": s.billing,
        "CreatedTimestamp": s.created, "UpdatedTimestamp": s.updated,
    });
    if let Some(k) = &s.kms {
        v["KmsKeyId"] = json!(k);
    }
    v
}

fn apply(s: &mut EventDataStore, b: &Value) -> Result<(), CloudError> {
    if b["OrganizationEnabled"] == true {
        return Err(error(
            "UnsupportedOperationException",
            "MCLE does not model organization event data stores",
        ));
    }
    if let Some(name) = b["Name"].as_str() {
        let ok = (3..=128).contains(&name.len())
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c));
        if !ok {
            return Err(invalid(format!("{name:?} is not a valid name")));
        }
        s.name = name.into();
    }
    if !b["AdvancedEventSelectors"].is_null() {
        s.selectors = selectors::advanced(&b["AdvancedEventSelectors"])?;
    }
    if let Some(v) = b["MultiRegionEnabled"].as_bool() {
        s.multi_region = v;
    }
    if let Some(v) = b["TerminationProtectionEnabled"].as_bool() {
        s.protected = v;
    }
    if let Some(mode) = b["BillingMode"].as_str() {
        match mode {
            "EXTENDABLE_RETENTION_PRICING" => {}
            "FIXED_RETENTION_PRICING" if s.billing == mode => {}
            // Only a new store can take the fixed price.
            "FIXED_RETENTION_PRICING" if s.arn.is_empty() => {}
            _ => return Err(invalid(format!("BillingMode cannot be set to {mode:?}"))),
        }
        s.billing = mode.into();
    }
    if !b["RetentionPeriod"].is_null() {
        let max = match s.billing.as_str() {
            "FIXED_RETENTION_PRICING" => 2557,
            _ => 3653,
        };
        s.retention = b["RetentionPeriod"]
            .as_u64()
            .filter(|n| (7..=max).contains(n))
            .ok_or_else(|| invalid(format!("RetentionPeriod must be between 7 and {max}")))?;
    }
    Ok(())
}

impl CloudTrail {
    /// A store of the request's account and region by ARN or ID, with its state key.
    pub(crate) fn find_store(
        &self,
        ctx: &RequestContext,
        named: &str,
    ) -> Result<(String, EventDataStore), CloudError> {
        let (account, region) = location(ctx);
        let prefix = format!("arn:aws:cloudtrail:{region}:{account}:eventdatastore/");
        let id = match named.starts_with("arn:") {
            true => named.strip_prefix(&prefix).unwrap_or_default(),
            false => named,
        };
        let key = format!("{account}/{region}/{id}");
        let now = self.now();
        self.stores
            .get(&ctx.sandbox, &key)
            .filter(|s| !id.is_empty() && s.deleted.is_none_or(|d| now - d < RESTORE_SECONDS))
            .map(|s| (key, s))
            .ok_or_else(|| {
                error(
                    "EventDataStoreNotFoundException",
                    format!("The event data store {named} was not found"),
                )
            })
    }

    fn live_stores(&self, ctx: &RequestContext) -> Vec<(String, EventDataStore)> {
        let (account, region) = location(ctx);
        let now = self.now();
        let mut all = self
            .stores
            .list(&ctx.sandbox, &format!("{account}/{region}/"));
        all.retain(|(_, s)| s.deleted.is_none_or(|d| now - d < RESTORE_SECONDS));
        all
    }

    fn named(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<(String, EventDataStore), CloudError> {
        self.find_store(ctx, b["EventDataStore"].as_str().unwrap_or_default())
    }

    fn active(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<(String, EventDataStore), CloudError> {
        let (key, s) = self.named(ctx, b)?;
        match s.deleted {
            None => Ok((key, s)),
            Some(_) => Err(error(
                "InactiveEventDataStoreException",
                "The event data store is pending deletion",
            )),
        }
    }

    fn name_taken(&self, ctx: &RequestContext, name: &str, arn: &str) -> Result<(), CloudError> {
        match self
            .live_stores(ctx)
            .iter()
            .any(|(_, s)| s.name == name && s.arn != arn)
        {
            true => Err(error(
                "EventDataStoreAlreadyExistsException",
                format!("An event data store named {name} already exists"),
            )),
            false => Ok(()),
        }
    }

    pub(crate) fn create_store(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        if b["Name"].as_str().is_none() {
            return Err(invalid("Name is required"));
        }
        if !b["KmsKeyId"].is_null() {
            return Err(error(
                "UnsupportedOperationException",
                "MCLE does not encrypt event data stores with a KMS key",
            ));
        }
        let now = self.now();
        let mut s = EventDataStore {
            arn: String::new(),
            name: String::new(),
            selectors: selectors::default_advanced(),
            multi_region: true,
            retention: match b["BillingMode"].as_str() {
                Some("FIXED_RETENTION_PRICING") => 2557,
                _ => 366,
            },
            protected: true,
            billing: "EXTENDABLE_RETENTION_PRICING".into(),
            kms: None,
            ingesting: b["StartIngestion"].as_bool().unwrap_or(true),
            created: now,
            updated: now,
            deleted: None,
            tags: tags_of(&b["TagsList"])?,
        };
        apply(&mut s, b)?;
        let _guard = self.lock();
        self.name_taken(ctx, &s.name, "")?;
        if self.live_stores(ctx).len() >= MAX_STORES {
            return Err(error(
                "EventDataStoreMaxLimitExceededException",
                format!("at most {MAX_STORES} event data stores per region"),
            ));
        }
        let (account, region) = location(ctx);
        let id = self.host.ids.uuid().to_string();
        s.arn = format!("arn:aws:cloudtrail:{region}:{account}:eventdatastore/{id}");
        self.stores
            .put(&ctx.sandbox, &format!("{account}/{region}/{id}"), &s)?;
        let mut out = view(&s);
        out["TagsList"] = tag_list(&s.tags);
        Ok(out)
    }

    pub(crate) fn get_store(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        Ok(view(&self.named(ctx, b)?.1))
    }

    pub(crate) fn update_store(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (key, mut s) = self.active(ctx, b)?;
        if !b["KmsKeyId"].is_null() {
            return Err(error(
                "UnsupportedOperationException",
                "MCLE does not encrypt event data stores with a KMS key",
            ));
        }
        apply(&mut s, b)?;
        self.name_taken(ctx, &s.name, &s.arn)?;
        s.updated = self.now();
        self.stores.put(&ctx.sandbox, &key, &s)?;
        Ok(view(&s))
    }

    pub(crate) fn delete_store(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (key, mut s) = self.active(ctx, b)?;
        if s.protected {
            return Err(error(
                "EventDataStoreTerminationProtectedException",
                "Termination protection is enabled on the event data store",
            ));
        }
        s.deleted = Some(self.now());
        s.updated = self.now();
        self.stores.put(&ctx.sandbox, &key, &s)?;
        Ok(json!({}))
    }

    pub(crate) fn restore_store(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (key, mut s) = self.named(ctx, b)?;
        if s.deleted.take().is_none() {
            return Err(error(
                "InvalidEventDataStoreStatusException",
                "The event data store is not pending deletion",
            ));
        }
        self.name_taken(ctx, &s.name, &s.arn)?;
        s.updated = self.now();
        self.stores.put(&ctx.sandbox, &key, &s)?;
        Ok(view(&s))
    }

    pub(crate) fn set_ingestion(
        &self,
        ctx: &RequestContext,
        b: &Value,
        on: bool,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (key, mut s) = self.active(ctx, b)?;
        if s.ingesting == on {
            return Err(error(
                "InvalidEventDataStoreStatusException",
                format!("The event data store is {}", s.status()),
            ));
        }
        s.ingesting = on;
        s.updated = self.now();
        self.stores.put(&ctx.sandbox, &key, &s)?;
        Ok(json!({}))
    }

    pub(crate) fn list_stores(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let size = match &b["MaxResults"] {
            Value::Null => 100,
            v => v
                .as_u64()
                .filter(|n| (1..=1000).contains(n))
                .ok_or_else(|| {
                    error(
                        "InvalidMaxResultsException",
                        "MaxResults must be between 1 and 1000",
                    )
                })? as usize,
        };
        let after = b["NextToken"].as_str().unwrap_or_default();
        let mut rest = self
            .live_stores(ctx)
            .into_iter()
            .filter(|(k, _)| k.as_str() > after);
        let page: Vec<(String, EventDataStore)> = rest.by_ref().take(size).collect();
        let mut out =
            json!({"EventDataStores": page.iter().map(|(_, s)| view(s)).collect::<Vec<_>>()});
        if rest.next().is_some() {
            out["NextToken"] = json!(page.last().map(|p| p.0.clone()));
        }
        Ok(out)
    }
}
