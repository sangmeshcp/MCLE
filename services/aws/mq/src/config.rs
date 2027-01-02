//! Configurations and their revisions. The data is kept as sent, and no broker reads it.

use crate::catalog::{self, RABBITMQ};
use crate::{
    account_region, bad, conflict, not_found, paged, public, shown, str_of, tags, State, BROKER,
    CONFIGURATION,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use mcle_sdk::crud::CrudRecord;
use mcle_sdk::{CloudError, OpInput, RequestContext};
use serde_json::{json, Map, Value};

const MAX_DATA: usize = 256 * 1024;

/// The data of a new configuration's first revision, in base64.
fn default_data(engine: &str) -> String {
    let text = if engine == RABBITMQ {
        "# Default RabbitMQ configuration\n"
    } else {
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <broker xmlns=\"http://activemq.apache.org/schema/core\">\n</broker>\n"
    };
    STANDARD.encode(text)
}

impl State {
    pub(crate) fn configuration(
        &self,
        ctx: &RequestContext,
        id: &str,
    ) -> Result<CrudRecord, CloudError> {
        self.record(ctx, CONFIGURATION, id)
            .ok_or_else(|| not_found(format!("Configuration {id} does not exist.")))
    }

    /// Stores a new configuration and returns its id. The caller holds the lock.
    pub(crate) fn new_configuration(
        &self,
        ctx: &RequestContext,
        name: &str,
        version: &str,
        tags: Value,
        owner: Option<&str>,
        spelled: &str,
    ) -> Result<String, CloudError> {
        let engine = catalog::engine(spelled)?;
        if self
            .records(ctx, CONFIGURATION)
            .iter()
            .any(|c| c.body["name"] == name)
        {
            return Err(conflict(format!("Configuration {name} already exists.")));
        }
        let (account, region) = account_region(ctx);
        let id = format!("c-{}", self.host.ids.uuid());
        let now = self.now();
        let revision = json!({"revision": 1, "created": now});
        let body = json!({
            "id": id,
            "arn": format!("arn:aws:mq:{region}:{account}:configuration:{id}"),
            "name": name,
            "engineType": engine,
            "engineVersion": version,
            "authenticationStrategy": "SIMPLE",
            "created": now,
            "latestRevision": revision,
            "tags": tags,
            "_revisions": [{"revision": 1, "created": now, "data": default_data(engine)}],
            "_broker": owner,
            "_spelled": spelled,
        });
        self.insert(ctx, CONFIGURATION, &id, body)?;
        Ok(id)
    }

    /// Whether the data of a revision is the one MCLE's own brokers start with.
    pub(crate) fn is_default_data(record: &CrudRecord, revision: i64) -> bool {
        let data = revision_of(record, revision).map(|r| r["data"].clone());
        data.is_some_and(|d| d == default_data(str_of(&record.body, "engineType")).as_str())
    }

    pub(crate) fn create_configuration(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let b = &input.body;
        let name = str_of(b, "name");
        let valid = (1..=150).contains(&name.len())
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-._~".contains(&c));
        if !valid {
            return Err(bad(
                "name must be 1 to 150 letters, digits, hyphens, periods, underscores or tildes.",
            ));
        }
        let engine = catalog::engine(str_of(b, "engineType"))?;
        let version = catalog::version(engine, b["engineVersion"].as_str())?;
        if !matches!(str_of(b, "authenticationStrategy"), "" | "SIMPLE") {
            return Err(bad("Only SIMPLE authentication is supported."));
        }
        let tags = tags(&b["tags"], Map::new())?;
        let _guard = self.lock();
        let spelled = str_of(b, "engineType");
        let id = self.new_configuration(ctx, name, version, tags, None, spelled)?;
        let mut out = public(self.configuration(ctx, &id)?.body);
        for k in ["engineType", "engineVersion", "tags"] {
            out.as_object_mut().and_then(|o| o.remove(k));
        }
        Ok(out)
    }

    pub(crate) fn describe_configuration(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let id = input.param("ConfigurationId").unwrap_or_default();
        Ok(shown(&self.configuration(ctx, id)?.body))
    }

    pub(crate) fn list_configurations(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let all = self
            .records(ctx, CONFIGURATION)
            .into_iter()
            .map(|r| shown(&r.body))
            .collect();
        paged("configurations", all, input)
    }

    pub(crate) fn update_configuration(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let id = input.param("ConfigurationId").unwrap_or_default();
        let data = str_of(&input.body, "data");
        let text = STANDARD
            .decode(data)
            .ok()
            .filter(|d| !d.is_empty() && d.len() <= MAX_DATA)
            .and_then(|d| String::from_utf8(d).ok())
            .ok_or_else(|| bad("data must be base64-encoded text."))?;
        let _guard = self.lock();
        let record = self.configuration(ctx, id)?;
        if record.body["engineType"] != RABBITMQ && !text.contains("<broker") {
            return Err(bad("An ActiveMQ configuration is an XML <broker> element."));
        }
        let mut body = record.body.clone();
        let next = body["latestRevision"]["revision"].as_i64().unwrap_or(0) + 1;
        let mut revision = json!({"revision": next, "created": self.now()});
        if let Some(d) = input.body["description"].as_str() {
            revision["description"] = json!(d);
        }
        body["latestRevision"] = revision.clone();
        revision["data"] = json!(data);
        if let Some(all) = body["_revisions"].as_array_mut() {
            all.push(revision);
        }
        let mut out = public(body.clone());
        for k in [
            "engineType",
            "engineVersion",
            "tags",
            "authenticationStrategy",
        ] {
            out.as_object_mut().and_then(|o| o.remove(k));
        }
        out["warnings"] = json!([]);
        self.save(ctx, record, body)?;
        Ok(out)
    }

    pub(crate) fn delete_configuration(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let id = input.param("ConfigurationId").unwrap_or_default();
        let _guard = self.lock();
        let record = self.configuration(ctx, id)?;
        let used = self.records(ctx, BROKER).iter().any(|b| {
            ["current", "pending"]
                .iter()
                .any(|k| b.body["configurations"][k]["id"] == id)
        });
        if used {
            return Err(conflict(format!(
                "Configuration {id} is associated with a broker."
            )));
        }
        self.erase(ctx, &record);
        Ok(json!({ "configurationId": id }))
    }

    pub(crate) fn describe_revision(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let id = input.param("ConfigurationId").unwrap_or_default();
        let wanted = input.param("ConfigurationRevision").unwrap_or_default();
        let record = self.configuration(ctx, id)?;
        let mut out = wanted
            .parse()
            .ok()
            .and_then(|n| revision_of(&record, n))
            .ok_or_else(|| not_found(format!("Configuration {id} has no revision {wanted}.")))?
            .clone();
        out["configurationId"] = json!(id);
        out.as_object_mut().and_then(|o| o.remove("revision"));
        Ok(out)
    }

    pub(crate) fn list_revisions(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let id = input.param("ConfigurationId").unwrap_or_default();
        let record = self.configuration(ctx, id)?;
        let all = record.body["_revisions"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| {
                let mut r = r.clone();
                r.as_object_mut().and_then(|o| o.remove("data"));
                r
            })
            .collect();
        let mut out = paged("revisions", all, input)?;
        out["configurationId"] = json!(id);
        Ok(out)
    }
}

pub(crate) fn revision_of(record: &CrudRecord, revision: i64) -> Option<&Value> {
    record.body["_revisions"]
        .as_array()?
        .iter()
        .find(|r| r["revision"] == revision)
}
