#![forbid(unsafe_code)]
//! Vertex AI Search data stores, engines and documents as records. Nothing is indexed.

#[allow(clippy::all)]
#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::aip::{self, invalid, precondition, Kind, Records, Rules};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const COLLECTION: &str = "default_collection";

static DATA_STORE: Kind = Kind {
    collection: "dataStores",
    id_query: "dataStoreId",
    lro: Some("DataStore"),
    output_only: &[
        "billingEstimation",
        "cmekConfig",
        "createTime",
        "defaultSchemaId",
    ],
    immutable: &["contentConfig", "industryVertical"],
    timestamps: false,
};

static ENGINE: Kind = Kind {
    collection: "engines",
    id_query: "engineId",
    lro: Some("Engine"),
    output_only: &[
        "chatEngineMetadata",
        "cmekConfig",
        "createTime",
        "updateTime",
    ],
    immutable: &["appType", "industryVertical", "solutionType"],
    timestamps: true,
};

static DOCUMENT: Kind = Kind {
    collection: "documents",
    id_query: "documentId",
    lro: None,
    output_only: &["derivedStructData", "indexStatus", "indexTime"],
    immutable: &["id"],
    timestamps: false,
};

pub struct DiscoveryEngine {
    records: Records,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(DiscoveryEngine {
        records: Records::new(
            host,
            "gcp-discoveryengine",
            "gcp-discoveryengine-operations",
            "google.cloud.discoveryengine.v1",
        ),
        host: host.clone(),
    })
}

fn check_id(id: &str, max: usize) -> Result<(), CloudError> {
    let ok = (1..=max).contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    ok.then_some(())
        .ok_or_else(|| invalid(format!("Invalid resource id '{id}'.")))
}

fn required(body: &Value, field: &str) -> Result<(), CloudError> {
    match body[field].as_str() {
        Some(v) if !v.is_empty() => Ok(()),
        _ => Err(invalid(format!("`{field}` is required."))),
    }
}

impl DiscoveryEngine {
    fn check_data_stores(
        &self,
        sb: &SandboxId,
        name: &str,
        body: &Value,
    ) -> Result<(), CloudError> {
        let collection: Vec<&str> = name.split('/').take(6).collect();
        for id in body["dataStoreIds"].as_array().into_iter().flatten() {
            let id = id.as_str().unwrap_or_default();
            let store = format!("{}/dataStores/{id}", collection.join("/"));
            if self.records.get(sb, &store).is_none() {
                return Err(aip::not_found(&store));
            }
        }
        Ok(())
    }

    /// `documents:import` with an inline source.
    fn import(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let documents = input.body["inlineSource"]["documents"]
            .as_array()
            .ok_or_else(|| invalid("MCLE imports documents from inlineSource only."))?;
        let mode = input.body["reconciliationMode"]
            .as_str()
            .unwrap_or("INCREMENTAL");
        if !["INCREMENTAL", "FULL", "RECONCILIATION_MODE_UNSPECIFIED"].contains(&mode) {
            return Err(invalid("Unknown reconciliationMode."));
        }
        // `projects.….documents.import` names the branch that holds them.
        let branch = aip::name_of(&op.replace(".import", ".list"), input);
        let _guard = self.records.lock();
        self.records.require(sb, self.stored_parent(&branch))?;
        for document in documents {
            check_id(document["id"].as_str().unwrap_or_default(), 128)?;
        }
        let collection = format!("{branch}/documents");
        if mode == "FULL" {
            for (name, _) in self.records.list(sb, &collection) {
                self.records.remove(sb, &name);
            }
        }
        for document in documents {
            let id = document["id"].as_str().unwrap_or_default();
            let name = format!("{collection}/{id}");
            let mut body = document.clone();
            body["name"] = json!(name);
            self.records.put(sb, &name, &body)?;
        }
        let response = json!({
            "@type": "type.googleapis.com/google.cloud.discoveryengine.v1.ImportDocumentsResponse",
        });
        let mut operation = self.records.operation(sb, &branch, "import", response)?;
        operation["metadata"]["successCount"] = json!(documents.len().to_string());
        self.records.put_operation(sb, &operation)?;
        Ok(OpOutput::json(operation))
    }
}

impl Rules for DiscoveryEngine {
    fn stored_parent<'a>(&self, parent: &'a str) -> &'a str {
        let segments: Vec<&str> = parent.split('/').collect();
        match segments.len().checked_sub(2) {
            Some(at) if ["collections", "branches"].contains(&segments[at]) => {
                let drop = segments[at].len() + segments[at + 1].len() + 2;
                &parent[..parent.len() - drop]
            }
            _ => parent,
        }
    }

    fn create(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        name: &str,
        body: &mut Value,
    ) -> Result<(), CloudError> {
        let id = name.rsplit('/').next().unwrap_or_default();
        match kind.collection {
            "dataStores" => {
                check_id(id, 63)?;
                required(body, "displayName")?;
                required(body, "industryVertical")?;
                body["createTime"] = json!(mcle_cloud_gcp::ts(self.host.clock.now()));
                body["defaultSchemaId"] = json!("default_schema");
            }
            "engines" => {
                check_id(id, 63)?;
                required(body, "displayName")?;
                required(body, "solutionType")?;
                self.check_data_stores(&ctx.sandbox, name, body)?;
            }
            _ => {
                check_id(id, 128)?;
                body["id"] = json!(id);
            }
        }
        Ok(())
    }

    fn update(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        name: &str,
        _old: &Value,
        new: &mut Value,
    ) -> Result<(), CloudError> {
        match kind.collection {
            "dataStores" => required(new, "displayName"),
            "engines" => {
                required(new, "displayName")?;
                self.check_data_stores(&ctx.sandbox, name, new)
            }
            _ => Ok(()),
        }
    }

    fn delete(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        name: &str,
        _input: &OpInput,
    ) -> Result<(), CloudError> {
        let sb = &ctx.sandbox;
        if kind.collection == "dataStores" {
            let (collection, id) = name.rsplit_once("/dataStores/").unwrap_or_default();
            let used = self
                .records
                .list(sb, &format!("{collection}/engines"))
                .iter()
                .any(|(_, engine)| {
                    engine["dataStoreIds"]
                        .as_array()
                        .is_some_and(|ids| ids.iter().any(|i| i == id))
                });
            if used {
                return Err(precondition("The data store is used by an engine."));
            }
            let documents = format!("{name}/branches/-/documents");
            for (document, _) in self.records.list(sb, &documents) {
                self.records.remove(sb, &document);
            }
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl ServiceFacade for DiscoveryEngine {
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
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let name = meta.name;
        for (key, value) in &mut input.path_params {
            match key.as_str() {
                "locationsId" if !["global", "us", "eu"].contains(&value.as_str()) => {
                    return Err(invalid("The location must be global, us or eu."));
                }
                "collectionsId" if value != COLLECTION => {
                    return Err(aip::not_found(&format!("collections/{value}")));
                }
                // `default_branch` is the name of branch 0.
                "branchesId" if value == "default_branch" => *value = "0".into(),
                "branchesId" if value != "0" => {
                    return Err(invalid("MCLE serves the default branch only."));
                }
                _ => {}
            }
        }
        let (collection, verb) = name
            .rsplit_once('.')
            .map(|(head, verb)| (head.rsplit('.').next().unwrap_or_default(), verb))
            .unwrap_or_default();
        let kind = match (collection, verb) {
            ("operations", _) => return self.records.operations_op(ctx, name, &input),
            ("documents", "import") => return self.import(ctx, name, &input),
            ("dataStores", _) => &DATA_STORE,
            ("engines", _) => &ENGINE,
            ("documents", _) => &DOCUMENT,
            _ => return Err(CloudError::not_implemented("discoveryengine", name)),
        };
        self.records.serve(ctx, name, &input, kind, self)
    }
}
