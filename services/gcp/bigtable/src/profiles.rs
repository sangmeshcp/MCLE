//! App profiles. Every instance is made with a `default` one.

use crate::admin::{CLUSTER, INSTANCE};
use crate::{invalid, Bigtable};
use mcle_cloud_gcp::emulator::{not_found, update_mask};
use mcle_cloud_gcp::lists;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext, SandboxId};
use serde_json::{json, Value};

pub(crate) const PROFILE: &str = "bigtable_app_profile";
const MULTI: &str = "multiClusterRoutingUseAny";
const SINGLE: &str = "singleClusterRouting";

fn valid_id(id: &str) -> bool {
    (1..=50).contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}

impl Bigtable {
    pub(crate) fn default_profile(&self, sb: &SandboxId, instance: &str) -> Result<(), CloudError> {
        let name = format!("{instance}/appProfiles/default");
        let body = json!({"name": name, MULTI: {}, "etag": self.host.ids.hex(16)});
        self.records
            .insert(sb, PROFILE, "App profile", instance, &name, body)?;
        Ok(())
    }

    /// An app profile that sends its requests to `cluster` alone.
    pub(crate) fn profile_routing_to(
        &self,
        sb: &SandboxId,
        instance: &str,
        cluster: &str,
    ) -> Option<String> {
        self.records
            .children(sb, PROFILE, instance)
            .into_iter()
            .find(|p| p.body[SINGLE]["clusterId"] == json!(cluster))
            .map(|p| p.id)
    }

    /// The routing of a profile, checked.
    fn routing(&self, sb: &SandboxId, instance: &str, sent: &Value) -> Result<(), CloudError> {
        if sent[MULTI].is_object() == sent[SINGLE].is_object() {
            return Err(invalid(
                "Exactly one of multi_cluster_routing_use_any and single_cluster_routing is required.",
            ));
        }
        if sent[SINGLE].is_object() {
            let cluster = sent[SINGLE]["clusterId"].as_str().unwrap_or_default();
            let name = format!("{instance}/clusters/{cluster}");
            self.records.get(sb, CLUSTER, "Cluster", &name)?;
        }
        Ok(())
    }

    /// What a data request under `profile` may do.
    pub(crate) fn check_profile(
        &self,
        sb: &SandboxId,
        table: &str,
        profile: &str,
        method: &str,
    ) -> Result<(), CloudError> {
        let instance = table.split_once("/tables/").map_or("", |(i, _)| i);
        let name = format!("{instance}/appProfiles/{profile}");
        let body = self.records.get(sb, PROFILE, "App profile", &name)?.body;
        let transactional =
            method.ends_with("/ReadModifyWriteRow") || method.ends_with("/CheckAndMutateRow");
        let single = &body[SINGLE];
        if transactional && single["allowTransactionalWrites"] != json!(true) {
            return Err(invalid(format!(
                "App profile {name} does not allow single-row transactions."
            ))
            .with_code("FAILED_PRECONDITION"));
        }
        Ok(())
    }

    pub(crate) fn profile_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let instance = format!(
            "projects/{}/instances/{}",
            input.param("projectsId").unwrap_or_default(),
            input.param("instancesId").unwrap_or_default()
        );
        self.records.get(sb, INSTANCE, "Instance", &instance)?;
        let name = format!(
            "{instance}/appProfiles/{}",
            input.param("appProfilesId").unwrap_or_default()
        );
        let body = &input.body;
        Ok(OpOutput::json(match op.rsplit('.').next().unwrap_or(op) {
            "create" => {
                let id = input.query("appProfileId").unwrap_or_default();
                if !valid_id(id) {
                    return Err(invalid(format!("Invalid app_profile_id {id:?}.")));
                }
                self.routing(sb, &instance, body)?;
                let name = format!("{instance}/appProfiles/{id}");
                let mut record = body.clone();
                record["name"] = json!(name);
                record["etag"] = json!(self.host.ids.hex(16));
                self.records
                    .insert(sb, PROFILE, "App profile", &instance, &name, record)?
            }
            "get" => self.records.get(sb, PROFILE, "App profile", &name)?.body,
            "list" => {
                let all: Vec<Value> = self
                    .records
                    .children(sb, PROFILE, &instance)
                    .into_iter()
                    .map(|r| r.body)
                    .collect();
                lists::page(input, "appProfiles", all)?
            }
            "patch" => {
                let rec = self.records.get(sb, PROFILE, "App profile", &name)?;
                let fields = update_mask(input);
                if fields.is_empty() {
                    return Err(invalid("update_mask must name a field"));
                }
                let mut updated = rec.body.clone();
                for field in fields {
                    let top = field.split('.').next().unwrap_or_default();
                    match top {
                        MULTI
                        | SINGLE
                        | "description"
                        | "standardIsolation"
                        | "priority"
                        | "dataBoostIsolationReadOnly" => {}
                        other => return Err(invalid(format!("cannot update {other:?}"))),
                    }
                    let other = match top {
                        MULTI => Some(SINGLE),
                        SINGLE => Some(MULTI),
                        _ => None,
                    };
                    let Some(map) = updated.as_object_mut() else {
                        return Err(CloudError::internal("app profile is not an object"));
                    };
                    if let Some(other) = other.filter(|_| !body[top].is_null()) {
                        map.remove(other);
                    }
                    match body[top].is_null() {
                        true => map.remove(top),
                        false => map.insert(top.into(), body[top].clone()),
                    };
                }
                self.routing(sb, &instance, &updated)?;
                updated["etag"] = json!(self.host.ids.hex(16));
                let record = self.records.0.replace(sb, rec, updated)?.body;
                let meta = json!({});
                return self.operation(
                    ctx,
                    &name,
                    ("AppProfile", &record),
                    ("UpdateAppProfileMetadata", meta),
                );
            }
            "delete" => {
                self.records.get(sb, PROFILE, "App profile", &name)?;
                if name.ends_with("/appProfiles/default") {
                    return Err(invalid("The default app profile cannot be deleted.")
                        .with_code("FAILED_PRECONDITION"));
                }
                if self.records.0.delete(sb, PROFILE, &name).is_none() {
                    return Err(not_found("App profile", &name));
                }
                json!({})
            }
            _ => return Err(CloudError::not_implemented("bigtable", op)),
        }))
    }
}
