//! GCP IAM allow policies on any resource, predefined roles and their evaluation
//! (DESIGN.md §9.3). Shared by services exposing `getIamPolicy`/`setIamPolicy` and the evaluator.
//!
//! Policies are keyed by full resource name (`projects/p`, `projects/p/secrets/s`). A request is
//! allowed when a binding on the resource or any ancestor grants the caller a role containing the
//! permission and whose `condition`, if any, holds. A sandbox with no policies set is treated as
//! "IAM not modelled" and allows all. IAM v2 deny policies attached to a project are checked
//! first and apply whether or not allow policies exist.

use crate::{cel, identity};
use mcle_sdk::{
    AuthzEvaluator, AuthzRequest, CloudError, CloudId, Decision, Host, OpInput, OpOutput,
    PolicySet, RequestContext, SandboxId, Scope, Store,
};
use serde_json::{json, Value};

pub const NS: &str = "gcp-iam-policies";
pub const DENY_NS: &str = "gcp-iam-deny-policies";
const NUMBERS_NS: &str = "gcp:project-numbers";
const PARENTS_NS: &str = "gcp-iam-parents";
const ROLES_NS: &str = "gcp-iam-custom-roles";

fn store(host: &Host) -> Store<Value> {
    Store::new(host.state.clone(), NS)
}

pub fn deny_store(host: &Host) -> Store<Value> {
    Store::new(host.state.clone(), DENY_NS)
}

fn parents(host: &Host) -> Store<Vec<String>> {
    Store::new(host.state.clone(), PARENTS_NS)
}

/// Records what a resource's name does not say: the project of a bucket, or the resources a
/// function host stands for. Policies on any of `names` and their ancestors apply to `key`.
pub fn set_names(
    host: &Host,
    sb: &SandboxId,
    key: &str,
    names: &[String],
) -> Result<(), CloudError> {
    parents(host).put(sb, key, &names.to_vec())?;
    Ok(())
}

pub fn remove_names(host: &Host, sb: &SandboxId, key: &str) {
    parents(host).delete(sb, key);
}

/// Custom roles by name (`projects/p/roles/r`, `organizations/o/roles/r`). A deleted role keeps
/// its record with `"deleted": true`.
pub fn custom_roles(host: &Host) -> Store<Value> {
    Store::new(host.state.clone(), ROLES_NS)
}

pub fn put_role(host: &Host, sb: &SandboxId, role: &Value) -> Result<(), CloudError> {
    if let Some(name) = role["name"].as_str() {
        custom_roles(host).put(sb, name, role)?;
    }
    Ok(())
}

fn is_custom(role: &str) -> bool {
    (role.starts_with("projects/") || role.starts_with("organizations/"))
        && role.contains("/roles/")
}

/// Whether `role` gives `permission` on the resource whose own and ancestors' names are `names`.
fn holds(host: &Host, sb: &SandboxId, role: &str, permission: &str, names: &[String]) -> bool {
    if !is_custom(role) {
        return grants(role, permission);
    }
    // A project's role is only usable inside that project.
    let outside = role.split_once("/roles/").is_some_and(|(owner, _)| {
        owner.starts_with("projects/") && !names.iter().any(|n| n == owner)
    });
    let Some(def) = custom_roles(host).get(sb, role).filter(|_| !outside) else {
        return false;
    };
    def["stage"] != "DISABLED"
        && def["deleted"] != true
        && def["includedPermissions"]
            .as_array()
            .is_some_and(|all| all.iter().any(|p| p == permission))
}

/// A service account named under `projects/-` is in the project its address says.
fn canonical_name(resource: &str) -> String {
    if let Some(rest) = resource.strip_prefix("projects/-/serviceAccounts/") {
        let email = rest.split('/').next().unwrap_or_default();
        if let Some((_, domain)) = email.split_once('@') {
            if let Some(project) = domain.strip_suffix(".iam.gserviceaccount.com") {
                return format!("projects/{project}/serviceAccounts/{rest}");
            }
        }
    }
    resource.to_string()
}

/// Every resource whose policy applies to `resource`, itself first.
fn applicable(host: &Host, sb: &SandboxId, resource: &str) -> Vec<String> {
    let resource = canonical_name(resource);
    if resource.starts_with("hosts/") {
        let known = parents(host).get(sb, &resource).unwrap_or_default();
        return known.iter().flat_map(|n| lineage(n)).collect();
    }
    let mut out = lineage(&resource);
    if let Some(rest) = resource.strip_prefix("projects/_/buckets/") {
        let bucket = rest.split('/').next().unwrap_or_default();
        let key = format!("projects/_/buckets/{bucket}");
        out.retain(|n| n != "projects/_");
        // Managed folders above an object apply to it.
        if let Some((_, object)) = rest.split_once("/objects/") {
            for (at, _) in object.match_indices('/') {
                out.push(format!("{key}/managedFolders/{}", &object[..=at]));
            }
        }
        for parent in parents(host).get(sb, &key).unwrap_or_default() {
            out.extend(lineage(&parent));
        }
    }
    out
}

fn has_conditions(policy: &Value) -> bool {
    policy["bindings"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|b| b.get("condition").is_some_and(|c| !c.is_null()))
}

/// `policy` as a caller asking for `version` sees it: below 3, conditional bindings become
/// `{role}_withcond_{hash}` with the condition removed.
pub fn at_version(mut policy: Value, version: i64) -> Value {
    if version >= 3 || !has_conditions(&policy) {
        return policy;
    }
    policy["version"] = json!(1);
    for b in policy["bindings"].as_array_mut().into_iter().flatten() {
        if let Some(c) = b.as_object_mut().and_then(|o| o.remove("condition")) {
            let digest = crate::hash::md5(c.to_string().as_bytes());
            let hex: String = digest[..10].iter().map(|x| format!("{x:02x}")).collect();
            let role = b["role"].as_str().unwrap_or_default().to_string();
            b["role"] = json!(format!("{role}_withcond_{hex}"));
        }
    }
    policy
}

/// The policy on `resource`, or an empty version-1 policy.
pub fn get_policy(host: &Host, sb: &SandboxId, resource: &str) -> Value {
    store(host)
        .get(sb, &canonical_name(resource))
        .unwrap_or_else(|| json!({"version": 1, "etag": "ACAB"}))
}

/// Replaces the policy on `resource`. A non-empty `etag` that does not match the stored one is
/// rejected as a concurrent modification.
pub fn set_policy(
    host: &Host,
    sb: &SandboxId,
    resource: &str,
    mut policy: Value,
) -> Result<Value, CloudError> {
    // Two writers holding the same etag must not both pass the check.
    static WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _write = WRITE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let current = get_policy(host, sb, resource);
    if let Some(etag) = policy
        .get("etag")
        .and_then(Value::as_str)
        .filter(|e| !e.is_empty())
    {
        if current.get("etag").and_then(Value::as_str) != Some(etag) {
            return Err(CloudError::new(mcle_sdk::error::ErrorKind::Conflict, "There were concurrent policy changes. Please retry the whole read-modify-write with exponential backoff.")
                .with_code("ABORTED"));
        }
    }
    use base64::Engine;
    let etag = base64::engine::general_purpose::STANDARD.encode(host.ids.alnum(8));
    policy["etag"] = json!(etag);
    if policy.get("version").is_none() {
        policy["version"] = json!(1);
    }
    if has_conditions(&policy) && policy["version"].as_i64().unwrap_or(1) < 3 {
        return Err(CloudError::new(
            mcle_sdk::error::ErrorKind::InvalidArgument,
            "Invalid IAM policy: conditional role bindings require policy version 3.",
        ));
    }
    if let Some(o) = policy.as_object_mut() {
        o.retain(|k, _| matches!(k.as_str(), "version" | "etag" | "bindings" | "auditConfigs"));
    }
    store(host).put(sb, &canonical_name(resource), &policy)?;
    Ok(policy)
}

/// Permissions of the predefined roles MCLE models (abbreviated; wildcards allowed). Any other
/// role, custom roles included, grants nothing.
fn role_permissions(role: &str) -> Option<&'static [&'static str]> {
    Some(match role {
        "roles/owner" | "roles/editor" => &["*"],
        "roles/viewer" => &["*.get", "*.list", "*.getIamPolicy"],
        "roles/aiplatform.admin" => &["aiplatform.*"],
        "roles/aiplatform.user" => &["aiplatform.endpoints.predict"],
        "roles/certificatemanager.owner" => &["certificatemanager.*"],
        "roles/certificatemanager.viewer" => {
            &["certificatemanager.*.get", "certificatemanager.*.list"]
        }
        "roles/privateca.admin" => &["privateca.*"],
        "roles/privateca.auditor" => &["privateca.*.get", "privateca.*.list"],
        "roles/privateca.certificateRequester" => &["privateca.certificates.create"],
        "roles/privateca.certificateManager" => &[
            "privateca.certificates.create",
            "privateca.*.get",
            "privateca.*.list",
        ],
        "roles/cloudasset.viewer" | "roles/cloudasset.owner" => &["cloudasset.*"],
        "roles/batch.jobsAdmin" | "roles/batch.jobsEditor" => &["batch.*"],
        "roles/batch.jobsViewer" => &["batch.*.get", "batch.*.list"],
        "roles/file.editor" => &["file.*"],
        "roles/file.viewer" => &["file.*.get", "file.*.list"],
        "roles/clouddeploy.admin" => &["clouddeploy.*"],
        "roles/clouddeploy.viewer" => &["clouddeploy.*.get", "clouddeploy.*.list"],
        "roles/cloudbuild.builds.editor" => &["cloudbuild.builds.*"],
        "roles/cloudbuild.builds.viewer" => &["cloudbuild.builds.get", "cloudbuild.builds.list"],
        "roles/servicedirectory.admin" => &["servicedirectory.*"],
        "roles/servicedirectory.editor" => &["servicedirectory.*"],
        "roles/servicedirectory.viewer" => &[
            "servicedirectory.*.get",
            "servicedirectory.*.list",
            "servicedirectory.services.resolve",
        ],
        "roles/alloydb.admin" => &["alloydb.*"],
        "roles/alloydb.client" => &["alloydb.instances.connect", "alloydb.instances.get"],
        "roles/alloydb.viewer" => &["alloydb.*.get", "alloydb.*.list"],
        "roles/dataflow.admin" | "roles/dataflow.developer" => &["dataflow.*"],
        "roles/dataflow.viewer" => &["dataflow.*.get", "dataflow.*.list"],
        "roles/discoveryengine.admin" => &["discoveryengine.*"],
        "roles/discoveryengine.viewer" => &["discoveryengine.*.get", "discoveryengine.*.list"],
        "roles/managedkafka.admin" => &["managedkafka.*"],
        "roles/managedkafka.viewer" => &["managedkafka.*.get", "managedkafka.*.list"],
        "roles/secretmanager.admin" => &["secretmanager.*"],
        "roles/secretmanager.secretAccessor" => &["secretmanager.versions.access"],
        "roles/parametermanager.parameterAccessor" => &[
            "parametermanager.parameters.get",
            "parametermanager.parameters.list",
            "parametermanager.parameterVersions.get",
            "parametermanager.parameterVersions.list",
            "parametermanager.parameterVersions.render",
        ],
        "roles/secretmanager.viewer" => &[
            "secretmanager.secrets.get",
            "secretmanager.secrets.list",
            "secretmanager.secrets.getIamPolicy",
            "secretmanager.versions.get",
            "secretmanager.versions.list",
            "secretmanager.locations.*",
        ],
        "roles/secretmanager.secretVersionAdder" => &["secretmanager.versions.add"],
        "roles/secretmanager.secretVersionManager" => &[
            "secretmanager.versions.add",
            "secretmanager.versions.destroy",
            "secretmanager.versions.disable",
            "secretmanager.versions.enable",
            "secretmanager.versions.get",
            "secretmanager.versions.list",
        ],
        "roles/iam.serviceAccountAdmin" => &["iam.serviceAccounts.*"],
        "roles/iam.serviceAccountUser" => &[
            "iam.serviceAccounts.actAs",
            "iam.serviceAccounts.get",
            "iam.serviceAccounts.list",
        ],
        "roles/iam.serviceAccountTokenCreator" => &[
            "iam.serviceAccounts.getAccessToken",
            "iam.serviceAccounts.signBlob",
            "iam.serviceAccounts.signJwt",
            "iam.serviceAccounts.getOpenIdToken",
            "iam.serviceAccounts.implicitDelegation",
        ],
        "roles/iam.serviceAccountKeyAdmin" => &[
            "iam.serviceAccountKeys.*",
            "iam.serviceAccounts.get",
            "iam.serviceAccounts.list",
        ],
        "roles/iam.roleAdmin" => &["iam.roles.*", "resourcemanager.projects.get"],
        "roles/iam.roleViewer" => &["iam.roles.get", "iam.roles.list"],
        "roles/iam.workloadIdentityPoolAdmin" => &[
            "iam.workloadIdentityPools.*",
            "iam.workloadIdentityPoolProviders.*",
        ],
        "roles/iam.workloadIdentityPoolViewer" => &[
            "iam.workloadIdentityPools.get",
            "iam.workloadIdentityPools.list",
            "iam.workloadIdentityPoolProviders.get",
            "iam.workloadIdentityPoolProviders.list",
        ],
        "roles/resourcemanager.projectIamAdmin" => &[
            "resourcemanager.projects.getIamPolicy",
            "resourcemanager.projects.setIamPolicy",
        ],
        "roles/bigtable.admin" => &["bigtable.*"],
        "roles/bigtable.user" => &[
            "bigtable.tables.readRows",
            "bigtable.tables.mutateRows",
            "bigtable.tables.sampleRowKeys",
            "bigtable.tables.checkConsistency",
            "bigtable.tables.generateConsistencyToken",
            "bigtable.tables.get",
            "bigtable.tables.list",
            "bigtable.instances.get",
            "bigtable.instances.list",
            "bigtable.clusters.get",
            "bigtable.clusters.list",
        ],
        "roles/bigtable.reader" => &[
            "bigtable.tables.readRows",
            "bigtable.tables.sampleRowKeys",
            "bigtable.tables.get",
            "bigtable.tables.list",
            "bigtable.instances.get",
            "bigtable.instances.list",
            "bigtable.clusters.get",
            "bigtable.clusters.list",
        ],
        "roles/bigquery.admin" => &["bigquery.*"],
        "roles/bigquery.dataEditor" => &[
            "bigquery.datasets.create",
            "bigquery.datasets.get",
            "bigquery.tables.*",
            "bigquery.routines.*",
        ],
        "roles/bigquery.dataViewer" => &[
            "bigquery.datasets.get",
            "bigquery.tables.get",
            "bigquery.tables.list",
            "bigquery.tables.getData",
            "bigquery.routines.get",
            "bigquery.routines.list",
        ],
        "roles/bigquery.jobUser" => &["bigquery.jobs.create", "bigquery.jobs.get"],
        "roles/bigquery.user" => &[
            "bigquery.jobs.create",
            "bigquery.jobs.get",
            "bigquery.jobs.list",
            "bigquery.datasets.create",
            "bigquery.datasets.get",
            "bigquery.tables.list",
        ],
        "roles/spanner.admin" => &["spanner.*"],
        "roles/spanner.databaseAdmin" => &[
            "spanner.databases.*",
            "spanner.sessions.*",
            "spanner.databaseOperations.*",
            "spanner.instances.get",
            "spanner.instances.list",
        ],
        "roles/spanner.viewer" => &[
            "spanner.instances.get",
            "spanner.instances.list",
            "spanner.databases.list",
            "spanner.instanceConfigs.get",
            "spanner.instanceConfigs.list",
        ],
        "roles/spanner.backupAdmin" => &[
            "spanner.backups.create",
            "spanner.backups.get",
            "spanner.backups.list",
            "spanner.backups.update",
            "spanner.backups.delete",
            "spanner.backups.copy",
            "spanner.backups.getIamPolicy",
            "spanner.backups.setIamPolicy",
            "spanner.backupOperations.*",
            "spanner.databases.createBackup",
            "spanner.databases.get",
            "spanner.databases.list",
            "spanner.instances.get",
            "spanner.instances.list",
        ],
        "roles/spanner.restoreAdmin" => &[
            "spanner.backups.get",
            "spanner.backups.list",
            "spanner.backups.restoreDatabase",
            "spanner.databaseOperations.*",
            "spanner.databases.create",
            "spanner.databases.get",
            "spanner.databases.list",
            "spanner.instances.get",
            "spanner.instances.list",
        ],
        "roles/spanner.databaseUser" => &[
            "spanner.databases.select",
            "spanner.databases.read",
            "spanner.databases.write",
            "spanner.databases.get",
            "spanner.databases.getDdl",
            "spanner.databases.updateDdl",
            "spanner.databases.partitionQuery",
            "spanner.databases.partitionRead",
            "spanner.databases.beginReadOnlyTransaction",
            "spanner.databases.beginOrRollbackReadWriteTransaction",
            "spanner.databases.beginPartitionedDmlTransaction",
            "spanner.sessions.*",
            "spanner.instances.get",
        ],
        "roles/spanner.databaseReader" => &[
            "spanner.databases.select",
            "spanner.databases.read",
            "spanner.databases.get",
            "spanner.databases.getDdl",
            "spanner.databases.partitionQuery",
            "spanner.databases.partitionRead",
            "spanner.databases.beginReadOnlyTransaction",
            "spanner.sessions.*",
            "spanner.instances.get",
        ],
        "roles/storage.admin" => &["storage.*"],
        "roles/storage.objectViewer" => &["storage.objects.get", "storage.objects.list"],
        "roles/storage.objectCreator" => &["storage.objects.create"],
        "roles/storage.objectAdmin" => &["storage.objects.*"],
        "roles/storage.objectUser" => &[
            "storage.objects.create",
            "storage.objects.delete",
            "storage.objects.get",
            "storage.objects.list",
            "storage.objects.update",
        ],
        "roles/storage.legacyBucketReader" => &["storage.buckets.get", "storage.objects.list"],
        "roles/storage.legacyBucketWriter" => &[
            "storage.buckets.get",
            "storage.objects.list",
            "storage.objects.create",
            "storage.objects.delete",
        ],
        "roles/storage.legacyBucketOwner" => &[
            "storage.buckets.get",
            "storage.buckets.update",
            "storage.buckets.getIamPolicy",
            "storage.buckets.setIamPolicy",
            "storage.objects.list",
            "storage.objects.create",
            "storage.objects.delete",
        ],
        "roles/storage.legacyObjectReader" => &["storage.objects.get"],
        "roles/pubsub.admin" => &["pubsub.*"],
        "roles/pubsub.editor" => &[
            "pubsub.topics.create",
            "pubsub.topics.delete",
            "pubsub.topics.get",
            "pubsub.topics.list",
            "pubsub.topics.update",
            "pubsub.topics.publish",
            "pubsub.topics.attachSubscription",
            "pubsub.subscriptions.*.get",
            "pubsub.subscriptions.create",
            "pubsub.subscriptions.delete",
            "pubsub.subscriptions.get",
            "pubsub.subscriptions.list",
            "pubsub.subscriptions.update",
            "pubsub.subscriptions.consume",
        ],
        "roles/pubsub.viewer" => &[
            "pubsub.topics.get",
            "pubsub.topics.list",
            "pubsub.subscriptions.get",
            "pubsub.subscriptions.list",
        ],
        "roles/workflows.admin" | "roles/workflows.editor" => &["workflows.*"],
        "roles/workflows.viewer" => &["workflows.*.get", "workflows.*.list"],
        "roles/workflows.invoker" => &["workflows.executions.*", "workflows.workflows.get"],
        "roles/pubsub.publisher" => &["pubsub.topics.publish"],
        "roles/pubsub.subscriber" => &[
            "pubsub.subscriptions.consume",
            "pubsub.topics.attachSubscription",
        ],
        "roles/cloudkms.admin" => &[
            "cloudkms.keyRings.*",
            "cloudkms.cryptoKeys.*",
            "cloudkms.cryptoKeyVersions.create",
            "cloudkms.cryptoKeyVersions.destroy",
            "cloudkms.cryptoKeyVersions.get",
            "cloudkms.cryptoKeyVersions.list",
            "cloudkms.cryptoKeyVersions.restore",
            "cloudkms.cryptoKeyVersions.update",
            "cloudkms.importJobs.*",
        ],
        "roles/cloudkms.viewer" => &["cloudkms.*.get", "cloudkms.*.list"],
        "roles/cloudkms.cryptoKeyEncrypter" => &["cloudkms.cryptoKeyVersions.useToEncrypt"],
        "roles/cloudkms.cryptoKeyDecrypter" => &["cloudkms.cryptoKeyVersions.useToDecrypt"],
        "roles/cloudkms.cryptoKeyEncrypterDecrypter" => &[
            "cloudkms.cryptoKeyVersions.useToEncrypt",
            "cloudkms.cryptoKeyVersions.useToDecrypt",
        ],
        "roles/cloudkms.signer" => &["cloudkms.cryptoKeyVersions.useToSign"],
        "roles/cloudkms.verifier" => &[
            "cloudkms.cryptoKeyVersions.useToVerify",
            "cloudkms.cryptoKeyVersions.viewPublicKey",
        ],
        "roles/cloudkms.signerVerifier" => &[
            "cloudkms.cryptoKeyVersions.useToSign",
            "cloudkms.cryptoKeyVersions.useToVerify",
            "cloudkms.cryptoKeyVersions.viewPublicKey",
        ],
        "roles/cloudkms.publicKeyViewer" => &["cloudkms.cryptoKeyVersions.viewPublicKey"],
        "roles/cloudkms.cryptoOperator" => &[
            "cloudkms.cryptoKeyVersions.useToEncrypt",
            "cloudkms.cryptoKeyVersions.useToDecrypt",
            "cloudkms.cryptoKeyVersions.useToSign",
            "cloudkms.cryptoKeyVersions.useToVerify",
            "cloudkms.cryptoKeyVersions.viewPublicKey",
            "cloudkms.locations.generateRandomBytes",
        ],
        "roles/datastore.owner" => &["datastore.*"],
        "roles/datastore.user" => &[
            "datastore.databases.get",
            "datastore.databases.list",
            "datastore.entities.*",
            "datastore.indexes.list",
            "datastore.namespaces.get",
            "datastore.namespaces.list",
            "datastore.statistics.get",
            "datastore.statistics.list",
        ],
        "roles/datastore.viewer" => &[
            "datastore.databases.get",
            "datastore.databases.list",
            "datastore.entities.get",
            "datastore.entities.list",
            "datastore.indexes.get",
            "datastore.indexes.list",
            "datastore.namespaces.get",
            "datastore.namespaces.list",
            "datastore.statistics.get",
            "datastore.statistics.list",
        ],
        "roles/cloudtasks.admin" => &["cloudtasks.*"],
        "roles/cloudtasks.viewer" => &[
            "cloudtasks.*.get",
            "cloudtasks.*.list",
            "cloudtasks.tasks.get",
            "cloudtasks.tasks.list",
            "cloudtasks.queues.get",
            "cloudtasks.queues.list",
        ],
        "roles/cloudtasks.queueAdmin" => &["cloudtasks.queues.*"],
        "roles/cloudtasks.enqueuer" => &["cloudtasks.tasks.create", "cloudtasks.tasks.fullView"],
        "roles/cloudtasks.taskRunner" => &["cloudtasks.tasks.run", "cloudtasks.tasks.fullView"],
        "roles/cloudtasks.taskDeleter" => &["cloudtasks.tasks.delete"],
        "roles/logging.admin" => &["logging.*"],
        "roles/logging.viewer" => &[
            "logging.logEntries.list",
            "logging.logs.list",
            "logging.logMetrics.get",
            "logging.logMetrics.list",
            "logging.sinks.get",
            "logging.sinks.list",
        ],
        "roles/logging.privateLogViewer" => &[
            "logging.logEntries.list",
            "logging.privateLogEntries.list",
            "logging.logs.list",
            "logging.logMetrics.get",
            "logging.logMetrics.list",
            "logging.sinks.get",
            "logging.sinks.list",
        ],
        "roles/logging.logWriter" => &["logging.logEntries.create"],
        "roles/logging.configWriter" => &[
            "logging.logMetrics.*",
            "logging.sinks.*",
            "logging.logs.list",
        ],
        "roles/monitoring.admin" => &["monitoring.*"],
        "roles/monitoring.editor" => &["monitoring.*"],
        "roles/monitoring.viewer" => &["monitoring.*.get", "monitoring.*.list"],
        "roles/monitoring.metricWriter" => &[
            "monitoring.timeSeries.create",
            "monitoring.metricDescriptors.create",
            "monitoring.metricDescriptors.get",
            "monitoring.metricDescriptors.list",
            "monitoring.monitoredResourceDescriptors.get",
            "monitoring.monitoredResourceDescriptors.list",
        ],
        "roles/monitoring.alertPolicyEditor" => &["monitoring.alertPolicies.*"],
        "roles/monitoring.dashboardEditor" => &["monitoring.dashboards.*"],
        "roles/monitoring.notificationChannelEditor" => &["monitoring.notificationChannels.*"],
        "roles/cloudtrace.admin" => &["cloudtrace.*"],
        "roles/cloudtrace.agent" => &["cloudtrace.traces.patch"],
        "roles/cloudtrace.user" => &["cloudtrace.traces.get", "cloudtrace.traces.list"],
        "roles/cloudfunctions.admin" => &["cloudfunctions.*"],
        "roles/cloudfunctions.developer" => &[
            "cloudfunctions.functions.create",
            "cloudfunctions.functions.delete",
            "cloudfunctions.functions.get",
            "cloudfunctions.functions.list",
            "cloudfunctions.functions.update",
            "cloudfunctions.functions.invoke",
            "cloudfunctions.functions.getIamPolicy",
            "cloudfunctions.functions.sourceCodeGet",
            "cloudfunctions.functions.sourceCodeSet",
        ],
        "roles/cloudfunctions.viewer" => &[
            "cloudfunctions.functions.get",
            "cloudfunctions.functions.list",
            "cloudfunctions.functions.getIamPolicy",
        ],
        "roles/cloudfunctions.invoker" => &["cloudfunctions.functions.invoke"],
        "roles/run.admin" => &["run.*"],
        "roles/run.developer" => &[
            "run.services.create",
            "run.services.delete",
            "run.services.get",
            "run.services.list",
            "run.services.update",
            "run.services.getIamPolicy",
            "run.routes.invoke",
        ],
        "roles/run.viewer" => &[
            "run.services.get",
            "run.services.list",
            "run.services.getIamPolicy",
        ],
        "roles/run.invoker" => &["run.routes.invoke"],
        "roles/container.admin" => &["container.*"],
        "roles/container.viewer" => &[
            "container.clusters.get",
            "container.clusters.list",
            "container.operations.get",
            "container.operations.list",
        ],
        "roles/container.clusterViewer" => &["container.clusters.get", "container.clusters.list"],
        _ => return None,
    })
}

fn glob(pattern: &str, value: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == value;
    }
    let mut rest = value;
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            let Some(r) = rest.strip_prefix(part) else {
                return false;
            };
            rest = r;
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else {
            let Some(at) = rest.find(part) else {
                return false;
            };
            rest = &rest[at + part.len()..];
        }
    }
    true
}

/// Whether `role` includes `permission`. Editor excludes IAM policy changes, as in GCP.
pub fn grants(role: &str, permission: &str) -> bool {
    if role == "roles/editor" && permission.ends_with(".setIamPolicy") {
        return false;
    }
    role_permissions(role).is_some_and(|all| all.iter().any(|p| glob(p, permission)))
}

/// Roles bound to `member` on `resource` or above that grant nothing because MCLE does not
/// model them.
fn unmodelled_roles(host: &Host, sb: &SandboxId, member: &str, resource: &str) -> Vec<String> {
    let mut out = Vec::new();
    for name in applicable(host, sb, resource) {
        let policy = get_policy(host, sb, &name);
        for b in policy["bindings"].as_array().into_iter().flatten() {
            let role = b["role"].as_str().unwrap_or_default();
            if names_member(b, member) && !is_custom(role) && role_permissions(role).is_none() {
                out.push(role.to_string());
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn names_member(binding: &Value, member: &str) -> bool {
    binding["members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|m| {
            m == member || m == "allUsers" || (m == "allAuthenticatedUsers" && member != "allUsers")
        })
}

/// `resource` and its ancestors: `projects/p/secrets/s` → [`projects/p/secrets/s`, `projects/p`].
pub fn lineage(resource: &str) -> Vec<String> {
    let segs: Vec<&str> = resource.split('/').collect();
    let above = (1..=segs.len().saturating_sub(1) / 2)
        .rev()
        .map(|n| segs[..n * 2].join("/"));
    std::iter::once(resource.to_string()).chain(above).collect()
}

pub struct GcpEvaluator {
    host: Host,
}

impl GcpEvaluator {
    pub fn new(host: &Host) -> Self {
        GcpEvaluator { host: host.clone() }
    }
}

/// Whether IAM is modelled in sandbox `sb` (any policy set).
pub fn modelled(host: &Host, sb: &SandboxId) -> bool {
    !store(host).list(sb, "").is_empty()
}

/// Bindings on `resource` or its ancestors granting `member` the `permission`, as `"<name>: <role>"`.
pub fn granted(
    host: &Host,
    sb: &SandboxId,
    member: &str,
    resource: &str,
    permission: &str,
) -> Vec<String> {
    let names = applicable(host, sb, resource);
    let env = cel_env(
        host,
        names.first().map_or(resource, String::as_str),
        permission,
    );
    let mut matched = Vec::new();
    for name in &names {
        let policy = get_policy(host, sb, name);
        for b in policy
            .get("bindings")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let role = b.get("role").and_then(Value::as_str).unwrap_or_default();
            let hit = names_member(b, member);
            let met = b.get("condition").filter(|c| !c.is_null()).is_none_or(|c| {
                c["expression"]
                    .as_str()
                    .is_some_and(|e| cel::evaluate(e, &env))
            });
            if hit && met && holds(host, sb, role, permission, &names) {
                matched.push(format!("{name}: {role}"));
            }
        }
    }
    matched
}

/// `secretmanager.googleapis.com/Secret` for `projects/p/secrets/s`.
fn resource_type(resource: &str, service: &str) -> String {
    let segs: Vec<&str> = resource.split('/').collect();
    let coll = |i: usize| segs.get(i).map(|c| c.trim_end_matches('s')).unwrap_or("");
    let n = segs.len();
    let kind: String = if n < 2 {
        String::new()
    } else if n >= 4 && coll(n - 2) == "version" {
        format!("{}{}", cap(coll(n - 4)), "Version")
    } else {
        cap(coll(n - 2))
    };
    let service = if n == 2 {
        "cloudresourcemanager"
    } else {
        service
    };
    format!("{service}.googleapis.com/{kind}")
}

fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

fn cel_env(host: &Host, resource: &str, permission: &str) -> cel::Env {
    let service = permission.split('.').next().unwrap_or_default();
    cel::Env {
        resource_name: resource.to_string(),
        resource_type: resource_type(resource, service),
        resource_service: format!("{service}.googleapis.com"),
        now: host.clock.now(),
    }
}

/// Deny-policy principals that stand for `member`.
fn deny_principals(member: &str) -> Vec<String> {
    let mut out = vec!["principalSet://goog/public:all".to_string()];
    if let Some(e) = member.strip_prefix("serviceAccount:") {
        out.push(format!(
            "principal://iam.googleapis.com/projects/-/serviceAccounts/{e}"
        ));
        out.push(format!("principal://goog/subject/{e}"));
    } else if let Some(e) = member.strip_prefix("user:") {
        out.push(format!("principal://goog/subject/{e}"));
    } else if member.starts_with("principal") {
        out.push(member.to_string());
    }
    out
}

/// `secretmanager.googleapis.com/secrets.create` for `secretmanager.secrets.create`.
pub fn deny_permission(permission: &str) -> String {
    match permission.split_once('.') {
        Some((svc, rest)) => format!("{svc}.googleapis.com/{rest}"),
        None => permission.to_string(),
    }
}

/// The project an attachment point (`cloudresourcemanager.googleapis.com%2Fprojects%2Fp`) names.
pub fn attachment_project(attachment: &str) -> Option<String> {
    let decoded = attachment.replace("%2F", "/").replace("%2f", "/");
    decoded
        .strip_prefix("cloudresourcemanager.googleapis.com/projects/")
        .map(|p| p.trim_end_matches('/').to_string())
}

/// The deny policy and rule that block `member` from `permission` on `resource`, if any.
pub fn denied(
    host: &Host,
    sb: &SandboxId,
    member: &str,
    resource: &str,
    permission: &str,
) -> Option<String> {
    let names = applicable(host, sb, resource);
    let project = names
        .iter()
        .rev()
        .find(|n| n.starts_with("projects/"))?
        .clone();
    let resource = names.first().map_or(resource, String::as_str);
    let fq = deny_permission(permission);
    let who = deny_principals(member);
    let env = cel_env(host, resource, permission);
    let strs = |v: &Value, k: &str| -> Vec<String> {
        v[k].as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    };
    for (_, p) in deny_store(host).list(sb, "") {
        let name = p["name"].as_str().unwrap_or_default();
        let attach = name.split('/').nth(1).unwrap_or_default();
        if attachment_project(attach).map(|x| format!("projects/{x}")) != Some(project.clone()) {
            continue;
        }
        for rule in p["rules"].as_array().into_iter().flatten() {
            let r = &rule["denyRule"];
            let principal = strs(r, "deniedPrincipals").iter().any(|d| who.contains(d))
                && !strs(r, "exceptionPrincipals")
                    .iter()
                    .any(|d| who.contains(d));
            let perm = strs(r, "deniedPermissions").iter().any(|d| glob(d, &fq))
                && !strs(r, "exceptionPermissions").iter().any(|d| glob(d, &fq));
            let cond = r
                .pointer("/denialCondition/expression")
                .and_then(Value::as_str)
                .is_none_or(|e| cel::judge(e, &env) != Some(false));
            if principal && perm && cond {
                return Some(name.to_string());
            }
        }
    }
    None
}

/// Full resource name from discovery path params: `projectsId=p, secretsId=s` →
/// `projects/p/secrets/s`; a `resource` param (Resource Manager v1) is a project id.
pub fn resource_name(input: &OpInput) -> String {
    if let Some(r) = input.param("resource") {
        return if r.contains('/') {
            r.to_string()
        } else {
            format!("projects/{r}")
        };
    }
    input
        .path_params
        .iter()
        .map(|(k, v)| format!("{}/{v}", k.trim_end_matches("Id")))
        .collect::<Vec<_>>()
        .join("/")
}

/// Serves `*.getIamPolicy`, `*.setIamPolicy` and `*.testIamPermissions` on `resource`;
/// `None` for any other operation.
pub fn serve_policy_op(
    host: &Host,
    ctx: &RequestContext,
    op: &str,
    resource: &str,
    input: &OpInput,
) -> Option<Result<OpOutput, CloudError>> {
    let sb = &ctx.sandbox;
    Some(if op.ends_with(".getIamPolicy") {
        let requested = input
            .body
            .pointer("/options/requestedPolicyVersion")
            .and_then(Value::as_i64)
            .or_else(|| {
                [
                    "options.requestedPolicyVersion",
                    "optionsRequestedPolicyVersion",
                ]
                .iter()
                .find_map(|k| input.query(k)?.parse().ok())
            })
            .unwrap_or(1);
        Ok(OpOutput::json(at_version(
            get_policy(host, sb, resource),
            requested,
        )))
    } else if op.ends_with(".setIamPolicy") {
        let policy = input
            .body
            .get("policy")
            .cloned()
            .unwrap_or_else(|| json!({}));
        set_policy(host, sb, resource, policy).map(OpOutput::json)
    } else if op.ends_with(".testIamPermissions") {
        let asked: Vec<&str> = input
            .body
            .get("permissions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let held: Vec<&str> = asked
            .into_iter()
            .filter(|p| {
                !modelled(host, sb) || !granted(host, sb, &ctx.principal.id, resource, p).is_empty()
            })
            .collect();
        Ok(OpOutput::json(if held.is_empty() {
            json!({})
        } else {
            json!({ "permissions": held })
        }))
    } else {
        return None;
    })
}

/// Whether nothing says which project the bucket in `resource` is in.
fn unplaced_bucket(host: &Host, sb: &SandboxId, resource: &str) -> bool {
    resource
        .strip_prefix("projects/_/buckets/")
        .is_some_and(|rest| {
            let bucket = rest.split('/').next().unwrap_or_default();
            parents(host)
                .get(sb, &format!("projects/_/buckets/{bucket}"))
                .is_none()
        })
}

/// The name a request is judged on: what its path spells, or its project when that names no
/// resource IAM knows.
fn evaluated_name(host: &Host, sb: &SandboxId, named: Option<&str>, project: &str) -> String {
    let Some(r) = named else {
        return project.to_string();
    };
    if let Some(attached) = r.strip_prefix("policies/").and_then(|r| {
        let mut parts = r.split('/');
        let first = parts.next()?;
        // The attachment point is one escaped segment, or three once decoded.
        attachment_project(first).or_else(|| {
            let kind = parts.next()?;
            attachment_project(&format!("{first}/{kind}/{}", parts.next()?))
        })
    }) {
        return format!("projects/{attached}");
    }
    // No policy can be set on an organization or folder here, so those fall back to the project.
    let known = r.starts_with("projects/")
        || (r.starts_with("hosts/") && parents(host).get(sb, r).is_some());
    if known {
        r.to_string()
    } else {
        project.to_string()
    }
}

impl GcpEvaluator {
    /// Why `member`'s credentials no longer work at all.
    fn unusable(&self, sb: &SandboxId, member: &str) -> Option<String> {
        if let Some(email) = member.strip_prefix("serviceAccount:") {
            let why = match identity::blocked(&self.host, sb, email)? {
                identity::Blocked::Disabled => "disabled",
                identity::Blocked::Deleted => "deleted",
            };
            return Some(format!("service account {email} is {why}"));
        }
        identity::pool_blocks(&self.host, sb, member)
            .then(|| format!("the workload identity pool of {member} is disabled or deleted"))
    }
}

fn project_numbers(host: &Host) -> Store<String> {
    Store::new(host.state.clone(), NUMBERS_NS)
}

/// The number of the project `id`, remembered so that [`project_id`] can tell the id again.
pub fn register_project(host: &Host, sb: &SandboxId, id: &str) -> String {
    let number = crate::project_number(id);
    let ids = project_numbers(host);
    let key = trimmed(&number);
    if ids.get(sb, key).is_none() {
        let _ = ids.put(sb, key, &id.to_string());
    }
    number
}

/// Numbers compare by value: a client that parses one drops its leading zeros.
fn trimmed(number: &str) -> &str {
    number.trim_start_matches('0')
}

/// The id of a project addressed by id or number. A number nothing has named stays as it is.
pub fn project_id(host: &Host, sb: &SandboxId, project: &str) -> String {
    if project.is_empty() || !project.bytes().all(|b| b.is_ascii_digit()) {
        return project.to_string();
    }
    let number = trimmed(project);
    let is = |id: &str| !id.contains('/') && trimmed(&crate::project_number(id)) == number;
    if is(crate::DEFAULT_PROJECT) {
        return crate::DEFAULT_PROJECT.to_string();
    }
    if let Some(id) = project_numbers(host).get(sb, number) {
        return id;
    }
    // Projects with a policy, or holding a bucket made before numbers were remembered.
    store(host)
        .list(sb, "projects/")
        .into_iter()
        .map(|(name, _)| name)
        .chain(
            parents(host)
                .list(sb, "")
                .into_iter()
                .flat_map(|(_, names)| names),
        )
        .filter_map(|name| name.strip_prefix("projects/").map(str::to_string))
        .find(|id| is(id))
        .unwrap_or_else(|| project.to_string())
}

/// A resource of a project addressed by its number, renamed to the id its policy is set on.
fn by_project_id(host: &Host, sb: &SandboxId, resource: String) -> String {
    let Some(rest) = resource.strip_prefix("projects/") else {
        return resource;
    };
    let (project, tail) = rest.find('/').map_or((rest, ""), |at| rest.split_at(at));
    match project_id(host, sb, project) {
        id if id == project => resource,
        id => format!("projects/{id}{tail}"),
    }
}

impl AuthzEvaluator for GcpEvaluator {
    fn cloud(&self) -> CloudId {
        CloudId::GCP
    }

    fn evaluate(&self, req: &AuthzRequest, _policies: &PolicySet) -> Decision {
        let sb = SandboxId(
            req.context
                .get("mcle:sandbox")
                .cloned()
                .unwrap_or_else(|| "default".into()),
        );
        let project = match &req.scope {
            Scope::Gcp { project, .. } => format!("projects/{project}"),
            _ => String::new(),
        };
        let resource = evaluated_name(&self.host, &sb, req.resource.as_deref(), &project);
        let resource = by_project_id(&self.host, &sb, resource);
        let member = req.principal.id.as_str();
        // A missing bucket is judged by the request's project too, so it can still be a 404.
        let unplaced = unplaced_bucket(&self.host, &sb, &resource);
        if let Some(reason) = self.unusable(&sb, member) {
            return Decision::Deny {
                reason,
                matched: Vec::new(),
            };
        }
        let deny = |name: &str| denied(&self.host, &sb, member, name, &req.action);
        if let Some(policy) = deny(&resource).or_else(|| unplaced.then(|| deny(&project))?) {
            return Decision::Deny {
                reason: format!("denied by IAM deny policy {policy}"),
                matched: vec![policy],
            };
        }
        if !modelled(&self.host, &sb) {
            return Decision::Allow {
                matched: vec!["no IAM policies (IAM not modelled)".into()],
            };
        }
        let mut matched = granted(&self.host, &sb, member, &resource, &req.action);
        if matched.is_empty() && unplaced {
            matched = granted(&self.host, &sb, member, &project, &req.action);
        }
        if matched.is_empty() {
            let mut reason = format!("{member} lacks {} on {resource}", req.action);
            for role in unmodelled_roles(&self.host, &sb, member, &resource) {
                reason.push_str(&format!(
                    "; {role} is not modelled by MCLE and grants nothing"
                ));
            }
            Decision::Deny { reason, matched }
        } else {
            Decision::Allow { matched }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn roles_and_lineage() {
        assert!(grants(
            "roles/secretmanager.secretAccessor",
            "secretmanager.versions.access"
        ));
        assert!(!grants(
            "roles/secretmanager.secretAccessor",
            "secretmanager.secrets.delete"
        ));
        assert!(grants(
            "roles/parametermanager.parameterAccessor",
            "parametermanager.parameterVersions.get"
        ));
        assert!(grants("roles/viewer", "secretmanager.secrets.get"));
        assert!(!grants("roles/viewer", "secretmanager.secrets.create"));
        assert!(grants("roles/editor", "secretmanager.secrets.create"));
        assert!(!grants(
            "roles/editor",
            "resourcemanager.projects.setIamPolicy"
        ));
        assert_eq!(
            lineage("projects/p/secrets/s"),
            vec!["projects/p/secrets/s", "projects/p"]
        );
        assert_eq!(lineage("projects/p"), vec!["projects/p"]);
        assert_eq!(
            lineage("projects/p/global/networks/n"),
            vec![
                "projects/p/global/networks/n",
                "projects/p/global/networks",
                "projects/p"
            ]
        );
    }
}
