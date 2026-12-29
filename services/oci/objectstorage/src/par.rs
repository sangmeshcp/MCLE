//! Pre-authenticated requests, the calls made through their URLs, and namespace metadata.
//! A URL's token names the sandbox it was made in, as an anonymous call carries nothing else
//! to find it by; only a hash of the token is kept.

use crate::objects::{Bucket, Objects};
use mcle_cloud_oci::ocid;
use mcle_sdk::{CloudError, CrudTarget, OpInput, OpOutput, RequestContext};
use ring::digest::{digest, SHA256};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const PARS: &str = "oci.par";
const NAMESPACE: &str = "oci.namespacemetadata";

const ACCESS_TYPES: [&str; 6] = [
    "ObjectRead",
    "ObjectWrite",
    "ObjectReadWrite",
    "AnyObjectRead",
    "AnyObjectWrite",
    "AnyObjectReadWrite",
];

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hash_of(token: &str) -> String {
    hex(digest(&SHA256, token.as_bytes()).as_ref())
}

/// Percent-encodes an object name for a URL path, keeping its slashes.
fn encode(name: &str) -> String {
    name.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn view(record: &Value) -> Value {
    let mut v = record.clone();
    if let Some(m) = v.as_object_mut() {
        m.remove("tokenHash");
        m.remove("bucketId");
    }
    v
}

fn missing() -> CloudError {
    ocid::not_found("PreauthenticatedRequest", "in the URL")
}

impl Objects {
    pub fn par_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Bucket,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let id = input.param("parId").unwrap_or_default();
        let one = || {
            self.legacy
                .get(sb, PARS, id)
                .filter(|r| r.body["bucketId"] == b.id.as_str())
                .ok_or_else(|| ocid::not_found("PreauthenticatedRequest", id))
        };
        match op {
            "CreatePreauthenticatedRequest" => self.create_par(ctx, b, input),
            "GetPreauthenticatedRequest" => Ok(OpOutput::json(view(&one()?.body))),
            "DeletePreauthenticatedRequest" => {
                let record = one()?;
                self.legacy.delete(sb, PARS, &record.id);
                Ok(OpOutput::empty(204))
            }
            _ => {
                let prefix = input.query("objectNamePrefix").unwrap_or_default();
                let limit: usize = input
                    .query("limit")
                    .and_then(|l| l.parse().ok())
                    .unwrap_or(1000);
                let skip: usize = input
                    .query("page")
                    .and_then(|p| p.parse().ok())
                    .unwrap_or(0);
                let mut records = self.legacy.list(sb, PARS, &b.id);
                records.retain(|r| {
                    r.parent == b.id
                        && r.body["objectName"]
                            .as_str()
                            .unwrap_or_default()
                            .starts_with(prefix)
                });
                records.sort_by_key(|r| r.created);
                let page: Vec<Value> = records
                    .iter()
                    .skip(skip)
                    .take(limit)
                    .map(|r| view(&r.body))
                    .collect();
                let next = skip + page.len();
                let mut out = OpOutput::json(json!(page));
                if next < records.len() {
                    out = out.with_header("opc-next-page", next.to_string());
                }
                Ok(out)
            }
        }
    }

    fn create_par(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let body = &input.body;
        let s = |f: &str| body[f].as_str().filter(|v| !v.is_empty());
        let name = s("name").ok_or_else(|| ocid::invalid("name is required"))?;
        let access = s("accessType").unwrap_or_default();
        if !ACCESS_TYPES.contains(&access) {
            return Err(ocid::invalid(format!("Unknown accessType '{access}'")));
        }
        let object = s("objectName");
        let any = access.starts_with("Any");
        if !any && object.is_none() {
            return Err(ocid::invalid("objectName is required for this accessType"));
        }
        let listing = s("bucketListingAction").unwrap_or("Deny");
        if !matches!(listing, "Deny" | "ListObjects") || (!any && listing != "Deny") {
            return Err(ocid::invalid("bucketListingAction is not valid"));
        }
        let now = self.host.clock.now();
        let expires = s("timeExpires")
            .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
            .filter(|t| *t > now)
            .ok_or_else(|| ocid::invalid("timeExpires must be a time in the future"))?;
        let token = format!(
            "mclepar-{}-{}",
            hex(ctx.sandbox.0.as_bytes()),
            self.host.ids.hex(48)
        );
        let id = self.host.ids.hex(32);
        let uri = format!(
            "/p/{token}/n/{}/b/{}/o/{}",
            b.namespace,
            b.name,
            encode(object.filter(|_| !any).unwrap_or_default())
        );
        let record = json!({
            "id": id,
            "name": name,
            "accessType": access,
            "objectName": object,
            "bucketListingAction": if any { json!(listing) } else { Value::Null },
            "timeExpires": mcle_cloud_oci::ts(expires),
            "timeCreated": mcle_cloud_oci::ts(now),
            "bucketId": b.id,
            "tokenHash": hash_of(&token),
        });
        let target = CrudTarget {
            id: id.clone(),
            name: id,
            parent: b.id.clone(),
        };
        self.legacy
            .create(&ctx.sandbox, PARS, &target, record.clone())?;
        let mut out = view(&record);
        out["fullPath"] = json!(format!("{}{uri}", ctx.public_base_url));
        out["accessUri"] = json!(uri);
        Ok(OpOutput::json(out))
    }

    /// The object operation `op` (`GetObjectViaPar`, …) stands for, once the URL's token is
    /// found to allow it on this bucket and object.
    pub fn check_par(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Bucket,
        input: &mut OpInput,
    ) -> Result<&'static str, CloudError> {
        let token = input.param("parToken").unwrap_or_default();
        let hash = hash_of(token);
        let now = mcle_cloud_oci::ts(self.host.clock.now());
        let record = self
            .legacy
            .list(&ctx.sandbox, PARS, &b.id)
            .into_iter()
            .find(|r| r.parent == b.id && r.body["tokenHash"] == hash.as_str())
            .map(|r| r.body)
            .filter(|r| r["timeExpires"].as_str().is_some_and(|t| t > now.as_str()))
            .ok_or_else(missing)?;
        let access = record["accessType"].as_str().unwrap_or_default();
        let scope = record["objectName"].as_str().unwrap_or_default();
        let (op, write) = match op {
            "GetObjectViaPar" => ("GetObject", false),
            "HeadObjectViaPar" => ("HeadObject", false),
            "PutObjectViaPar" => ("PutObject", true),
            _ => ("ListObjects", false),
        };
        let any = access.starts_with("Any");
        let allowed = if write {
            access.ends_with("Write")
        } else {
            access.ends_with("Read") || access.ends_with("ReadWrite")
        };
        if op == "ListObjects" {
            if record["bucketListingAction"] != "ListObjects" {
                return Err(missing());
            }
            let asked = input.query("prefix").unwrap_or_default();
            if !asked.starts_with(scope) {
                if !scope.starts_with(asked) {
                    return Err(missing());
                }
                input.query.retain(|(k, _)| k != "prefix");
                input.query.push(("prefix".into(), scope.into()));
            }
            return Ok(op);
        }
        let name = input.param("objectName").unwrap_or_default();
        let matches = if any {
            name.starts_with(scope)
        } else {
            name == scope
        };
        if !allowed || !matches {
            return Err(missing());
        }
        if input.header("opc-multipart").is_some() {
            return Err(ocid::invalid(
                "MCLE does not support multipart uploads through a pre-authenticated request",
            ));
        }
        // The URL grants the current version only.
        input.query.retain(|(k, _)| k != "versionId");
        Ok(op)
    }

    pub fn namespace_metadata(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let namespace = input.param("namespaceName").unwrap_or_default().to_string();
        let tenancy = ctx
            .principal
            .account
            .clone()
            .unwrap_or_else(|| mcle_cloud_oci::DEFAULT_TENANCY.into());
        let stored = self.legacy.get(&ctx.sandbox, NAMESPACE, &namespace);
        let mut v = stored.as_ref().map(|r| r.body.clone()).unwrap_or_else(|| {
            json!({
                "namespace": namespace,
                "defaultS3CompartmentId": tenancy,
                "defaultSwiftCompartmentId": tenancy,
            })
        });
        if op == "UpdateNamespaceMetadata" {
            for f in ["defaultS3CompartmentId", "defaultSwiftCompartmentId"] {
                if input.body[f].is_string() {
                    v[f] = input.body[f].clone();
                }
            }
            if stored.is_some() {
                self.legacy.delete(&ctx.sandbox, NAMESPACE, &namespace);
            }
            let target = CrudTarget {
                id: namespace.clone(),
                name: namespace,
                parent: String::new(),
            };
            self.legacy
                .create(&ctx.sandbox, NAMESPACE, &target, v.clone())?;
        }
        Ok(v)
    }
}
