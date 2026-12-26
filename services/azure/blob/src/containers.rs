//! Container operations of the Blob data plane, on the records the `storage` service keeps.

use crate::objects::{http_date, Objects};
use crate::{error, header, metadata, Blob, ACCOUNT, CONTAINER, VERSION};
use mcle_cloud_azure::shaper::{delete_descendants, seed_child};
use mcle_sdk::crud::CrudRecord;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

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
        if let Some(h) = UNSUPPORTED.iter().find(|h| header(input, h).is_some()) {
            return refuse(
                400,
                "UnsupportedHeader",
                &format!("MCLE does not support the {h} header."),
            );
        }
        if header(input, "x-ms-lease-id").is_some() {
            return refuse(
                412,
                "LeaseNotPresentWithContainerOperation",
                "There is currently no lease on the container.",
            );
        }
        if !valid_metadata(input) {
            return refuse(400, "InvalidMetadata", "The metadata specified is invalid.");
        }
        let existing = self.container_record(ctx, account, name);
        let mut out = match (op, existing) {
            ("Container_Create", Some(_)) => {
                return refuse(
                    409,
                    "ContainerAlreadyExists",
                    "The specified container already exists.",
                )
            }
            ("Container_Create", None) => {
                if !valid_name(name) {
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
                let parent = owner.body["id"].as_str().unwrap_or(&owner.id);
                let now = self.host.clock.now();
                seed_child(
                    self.engine(),
                    &ctx.sandbox,
                    CONTAINER,
                    &format!("{parent}/blobServices/default"),
                    &format!("containers/{name}"),
                    json!({"properties": {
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
                    }}),
                )?;
                let Some(rec) = self.container_record(ctx, account, name) else {
                    return Err(CloudError::internal("the container was not stored"));
                };
                tagged(OpOutput::empty(201), &rec)
            }
            (_, None) => {
                return refuse(
                    404,
                    "ContainerNotFound",
                    "The specified container does not exist.",
                )
            }
            ("Container_Delete", Some(rec)) => {
                delete_descendants(self.engine(), &ctx.sandbox, &rec.id);
                self.engine().delete(&ctx.sandbox, CONTAINER, &rec.id);
                self.objects
                    .engine
                    .purge(&ctx.sandbox, &Objects::bucket_key(account, name));
                OpOutput::empty(202)
            }
            ("Container_SetMetadata", Some(rec)) => {
                let mut body = rec.body.clone();
                body["properties"]["metadata"] = Value::Object(metadata(input));
                let rec = self.engine().replace(&ctx.sandbox, rec, body)?;
                tagged(OpOutput::empty(200), &rec)
            }
            (_, Some(rec)) => {
                let p = &rec.body["properties"];
                let mut out = tagged(OpOutput::empty(200), &rec);
                for (k, v) in [
                    ("x-ms-lease-status", "unlocked"),
                    ("x-ms-lease-state", "available"),
                    ("x-ms-has-immutability-policy", "false"),
                    ("x-ms-has-legal-hold", "false"),
                    ("x-ms-default-encryption-scope", "$account-encryption-key"),
                    ("x-ms-deny-encryption-scope-override", "false"),
                ] {
                    out.headers.push((k.into(), v.into()));
                }
                for (k, v) in p["metadata"].as_object().into_iter().flatten() {
                    out.headers.push((
                        format!("x-ms-meta-{k}"),
                        v.as_str().unwrap_or_default().to_string(),
                    ));
                }
                out
            }
        };
        out.headers.push(("x-ms-version".into(), VERSION.into()));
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
