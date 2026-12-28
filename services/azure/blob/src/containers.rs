//! Container operations of the Blob data plane, on the records the `storage` service keeps.

use crate::objects::{http_date, parse_http_date, xml, Objects};
use crate::service::{account_info, signed_identifiers, signed_identifiers_xml};
use crate::{error, header, lease, metadata, Blob, ACCOUNT, CONTAINER, VERSION};
use mcle_cloud_azure::shaper::{delete_descendants, seed_child};
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};
use time::Duration;

/// Soft-deleted containers, which keep their blobs until the retention ends.
const DELETED: &str = "deleted_container";

fn valid_name(name: &str) -> bool {
    matches!(name, "$root" | "$web" | "$logs")
        || (3..=63).contains(&name.len())
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            && !name.starts_with('-')
            && !name.ends_with('-')
            && !name.contains("--")
}

/// Metadata names are C# identifiers.
fn valid_metadata(input: &OpInput) -> bool {
    metadata(input).keys().all(|k| {
        k.chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// Conditions and options that are not acted on, so a request carrying one is refused.
const UNSUPPORTED: [&str; 6] = [
    "x-ms-default-encryption-scope",
    "x-ms-deny-encryption-scope-override",
    "if-match",
    "if-none-match",
    "if-modified-since",
    "if-unmodified-since",
];

pub(crate) struct Deleted {
    pub name: String,
    pub version: String,
    pub deleted_at: String,
    pub days: i64,
    pub etag: String,
    id: String,
    properties: Value,
}

impl Blob {
    fn account_record(&self, ctx: &RequestContext, account: &str) -> Option<CrudRecord> {
        let suffix = format!("/storageaccounts/{}", account.to_ascii_lowercase());
        self.engine()
            .list(&ctx.sandbox, ACCOUNT, "/")
            .into_iter()
            .find(|r| r.id.ends_with(&suffix))
    }

    fn container_record(
        &self,
        ctx: &RequestContext,
        account: &str,
        name: &str,
    ) -> Option<CrudRecord> {
        let suffix = format!(
            "/storageaccounts/{}/blobservices/default/containers/{}",
            account.to_ascii_lowercase(),
            name.to_ascii_lowercase()
        );
        self.engine()
            .list(&ctx.sandbox, CONTAINER, "/")
            .into_iter()
            .find(|r| r.id.ends_with(&suffix))
    }

    fn retention(&self, ctx: &RequestContext, account: &str) -> Option<i64> {
        let suffix = format!(
            "/storageaccounts/{}/blobservices/default",
            account.to_ascii_lowercase()
        );
        let props = self
            .engine()
            .list(&ctx.sandbox, "service_properties", "")
            .into_iter()
            .find(|r| r.id.ends_with(&suffix))?;
        let policy = &props.body["containerDeleteRetentionPolicy"];
        (policy["enabled"] == true).then(|| policy["days"].as_i64().unwrap_or(7))
    }

    pub(crate) fn deleted_containers(&self, ctx: &RequestContext, account: &str) -> Vec<Deleted> {
        let now = self.host.clock.now();
        let prefix = format!("deleted:{}/", account.to_ascii_lowercase());
        self.engine()
            .list(&ctx.sandbox, DELETED, "/")
            .into_iter()
            .filter(|r| r.id.starts_with(&prefix))
            .filter_map(|r| {
                let b = &r.body;
                let days = b["days"].as_i64()?;
                let at = b["deleted_at"].as_str()?;
                (now < parse_http_date(at)? + Duration::days(days)).then(|| Deleted {
                    name: b["name"].as_str().unwrap_or_default().into(),
                    version: b["version"].as_str().unwrap_or_default().into(),
                    deleted_at: at.into(),
                    days,
                    etag: b["etag"].as_str().unwrap_or_default().into(),
                    id: r.id.clone(),
                    properties: b["properties"].clone(),
                })
            })
            .collect()
    }

    fn gone_bucket(account: &str, name: &str, version: &str) -> String {
        format!("{}\u{2}gone{version}", Objects::bucket_key(account, name))
    }

    fn put_container(
        &self,
        ctx: &RequestContext,
        owner: &CrudRecord,
        name: &str,
        properties: Value,
    ) -> Result<CrudRecord, CloudError> {
        let parent = owner.body["id"].as_str().unwrap_or(&owner.id);
        let account = owner.id.rsplit('/').next().unwrap_or_default().to_string();
        seed_child(
            self.engine(),
            &ctx.sandbox,
            CONTAINER,
            &format!("{parent}/blobServices/default"),
            &format!("containers/{name}"),
            json!({ "properties": properties }),
        )?;
        self.container_record(ctx, &account, name)
            .ok_or_else(|| CloudError::internal("the container was not stored"))
    }

    /// Removes the container's record, keeping its blobs for Restore when soft delete is on.
    fn remove_container(
        &self,
        ctx: &RequestContext,
        account: &str,
        name: &str,
        rec: CrudRecord,
    ) -> Result<(), CloudError> {
        let key = Objects::bucket_key(account, name);
        if let Some(days) = self.retention(ctx, account) {
            let version = self.host.ids.hex(16).to_ascii_uppercase();
            let id = format!("deleted:{}/{name}/{version}", account.to_ascii_lowercase());
            let t = CrudTarget {
                id,
                name: name.into(),
                parent: "/".into(),
            };
            let body = json!({"name": name, "version": version, "days": days,
                "deleted_at": http_date(self.host.clock.now()),
                "etag": rec.body["etag"], "properties": rec.body["properties"]});
            self.engine().create(&ctx.sandbox, DELETED, &t, body)?;
            self.move_bucket(ctx, &key, &Self::gone_bucket(account, name, &version))?;
        }
        delete_descendants(self.engine(), &ctx.sandbox, &rec.id);
        self.engine().delete(&ctx.sandbox, CONTAINER, &rec.id);
        for suffix in ["", "\u{2}snapshots", "\u{2}deleted"] {
            self.objects
                .engine
                .purge(&ctx.sandbox, &format!("{key}{suffix}"));
        }
        lease::remove(self.engine(), &ctx.sandbox, &lease::key(&key, None));
        Ok(())
    }

    pub(crate) fn container_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        account: &str,
        name: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let method = input.method.as_str();
        let refuse = |status, code, message: &str| Ok(error(method, status, code, message));
        let Some(owner) = self.account_record(ctx, account) else {
            return refuse(
                404,
                "ResourceNotFound",
                "The specified resource does not exist.",
            );
        };
        // Conditions are honoured by the lease operations only.
        if let Some(h) = UNSUPPORTED.iter().find(|h| header(input, h).is_some()) {
            return refuse(
                400,
                "UnsupportedHeader",
                &format!("MCLE does not support the {h} header."),
            );
        }
        if !valid_metadata(input) {
            return refuse(400, "InvalidMetadata", "The metadata specified is invalid.");
        }
        if op == "Container_GetAccountInfo" {
            return Ok(account_info(self.engine(), ctx, account, input));
        }
        let existing = self.container_record(ctx, account, name);
        let creating = matches!(
            op,
            "Container_Create" | "Container_Restore" | "Container_Rename"
        );
        if creating && existing.is_some() {
            return refuse(
                409,
                "ContainerAlreadyExists",
                "The specified container already exists.",
            );
        }
        if creating && !valid_name(name) {
            return refuse(
                400,
                "InvalidResourceName",
                "The specified resource name contains invalid characters.",
            );
        }
        if header(input, "x-ms-blob-public-access").is_some() {
            return if owner.body["properties"]["allowBlobPublicAccess"] == true {
                refuse(
                    400,
                    "UnsupportedHeader",
                    "MCLE does not serve anonymous blob access.",
                )
            } else {
                refuse(
                    409,
                    "PublicAccessNotPermitted",
                    "Public access is not permitted on this storage account.",
                )
            };
        }
        let now = self.host.clock.now();
        let mut out = match (op, existing) {
            ("Container_Create", _) => {
                let properties = json!({
                    "publicAccess": "None",
                    "defaultEncryptionScope": "$account-encryption-key",
                    "denyEncryptionScopeOverride": false,
                    "hasImmutabilityPolicy": false,
                    "hasLegalHold": false,
                    "leaseState": "Available",
                    "leaseStatus": "Unlocked",
                    "deleted": false,
                    "remainingRetentionDays": 0,
                    "metadata": metadata(input),
                    "lastModifiedTime": now
                        .format(&time::format_description::well_known::Rfc3339)
                        .unwrap_or_default(),
                });
                let rec = self.put_container(ctx, &owner, name, properties)?;
                tagged(OpOutput::empty(201), &rec)
            }
            ("Container_Restore", _) => {
                let wanted = header(input, "x-ms-deleted-container-name").unwrap_or_default();
                let version = header(input, "x-ms-deleted-container-version").unwrap_or_default();
                let Some(d) = self
                    .deleted_containers(ctx, account)
                    .into_iter()
                    .find(|d| d.name == wanted && d.version == version)
                else {
                    return refuse(
                        404,
                        "ContainerNotFound",
                        "The specified container does not exist.",
                    );
                };
                let rec = self.put_container(ctx, &owner, name, d.properties.clone())?;
                self.move_bucket(
                    ctx,
                    &Self::gone_bucket(account, &d.name, &d.version),
                    &Objects::bucket_key(account, name),
                )?;
                self.engine().delete(&ctx.sandbox, DELETED, &d.id);
                tagged(OpOutput::empty(201), &rec)
            }
            ("Container_Rename", _) => {
                let source = header(input, "x-ms-source-container-name").unwrap_or_default();
                let Some(from) = self.container_record(ctx, account, source) else {
                    return refuse(
                        404,
                        "ContainerNotFound",
                        "The specified container does not exist.",
                    );
                };
                let key = Objects::bucket_key(account, source);
                let held = lease::read(self.engine(), &ctx.sandbox, &lease::key(&key, None), now);
                let given = header(input, "x-ms-source-lease-id");
                if held.state.locked() && !given.is_some_and(|g| g.eq_ignore_ascii_case(&held.id)) {
                    return refuse(
                        412,
                        "LeaseIdMissing",
                        "There is currently a lease on the source container.",
                    );
                }
                let rec = self.put_container(ctx, &owner, name, from.body["properties"].clone())?;
                self.move_bucket(ctx, &key, &Objects::bucket_key(account, name))?;
                delete_descendants(self.engine(), &ctx.sandbox, &from.id);
                self.engine().delete(&ctx.sandbox, CONTAINER, &from.id);
                lease::remove(self.engine(), &ctx.sandbox, &lease::key(&key, None));
                tagged(OpOutput::empty(200), &rec)
            }
            (_, None) => {
                return refuse(
                    404,
                    "ContainerNotFound",
                    "The specified container does not exist.",
                )
            }
            (op, Some(rec)) => {
                let lease_key = lease::key(&Objects::bucket_key(account, name), None);
                if let Some(verb) = op
                    .strip_prefix("Container_")
                    .filter(|v| v.ends_with("Lease"))
                {
                    let mut out = lease::operate(
                        self.engine(),
                        &ctx.sandbox,
                        &lease_key,
                        verb,
                        input,
                        now,
                        self.host.ids.uuid().to_string(),
                    )?;
                    if (200..300).contains(&out.status) {
                        out = tagged(out, &rec);
                    }
                    return Ok(out);
                }
                let held = lease::read(self.engine(), &ctx.sandbox, &lease_key, now);
                if let Some(out) = lease::guard(&held, input, op == "Container_Delete", "Container")
                {
                    return Ok(out);
                }
                match op {
                    "Container_Delete" => {
                        self.remove_container(ctx, account, name, rec)?;
                        OpOutput::empty(202)
                    }
                    "Container_SetMetadata" => {
                        let mut body = rec.body.clone();
                        body["properties"]["metadata"] = Value::Object(metadata(input));
                        let rec = self.engine().replace(&ctx.sandbox, rec, body)?;
                        tagged(OpOutput::empty(200), &rec)
                    }
                    "Container_SetAccessPolicy" => {
                        let text = String::from_utf8_lossy(&input.raw).into_owned();
                        let Some(list) = signed_identifiers(&text) else {
                            return refuse(
                                400,
                                "InvalidXmlDocument",
                                "XML specified is not syntactically valid.",
                            );
                        };
                        let mut body = rec.body.clone();
                        body["signedIdentifiers"] = Value::Array(list);
                        let rec = self.engine().replace(&ctx.sandbox, rec, body)?;
                        tagged(OpOutput::empty(200), &rec)
                    }
                    "Container_GetAccessPolicy" => tagged(
                        xml(200, signed_identifiers_xml(&rec.body["signedIdentifiers"])),
                        &rec,
                    ),
                    _ => {
                        let p = &rec.body["properties"];
                        let mut out = tagged(OpOutput::empty(200), &rec);
                        let status = if held.state.locked() {
                            "locked"
                        } else {
                            "unlocked"
                        };
                        for (k, v) in [
                            ("x-ms-lease-status", status),
                            ("x-ms-lease-state", held.state.name()),
                            ("x-ms-has-immutability-policy", "false"),
                            ("x-ms-has-legal-hold", "false"),
                            ("x-ms-default-encryption-scope", "$account-encryption-key"),
                            ("x-ms-deny-encryption-scope-override", "false"),
                        ] {
                            out.headers.push((k.into(), v.into()));
                        }
                        if held.state == lease::State::Leased {
                            let d = if held.duration < 0 {
                                "infinite"
                            } else {
                                "fixed"
                            };
                            out.headers.push(("x-ms-lease-duration".into(), d.into()));
                        }
                        for (k, v) in p["metadata"].as_object().into_iter().flatten() {
                            out.headers.push((
                                format!("x-ms-meta-{k}"),
                                v.as_str().unwrap_or_default().to_string(),
                            ));
                        }
                        out
                    }
                }
            }
        };
        if !out.headers.iter().any(|(k, _)| k == "x-ms-version") {
            out.headers.push(("x-ms-version".into(), VERSION.into()));
        }
        Ok(out)
    }
}

fn tagged(mut out: OpOutput, rec: &CrudRecord) -> OpOutput {
    let tag = rec.body["etag"].as_str().unwrap_or_default();
    out.headers.push(("etag".into(), tag.to_string()));
    out.headers
        .push(("last-modified".into(), http_date(rec.updated)));
    out
}
