//! The life of a certificate authority: creation, status, deletion, tags and permissions.

use crate::{error, invalid_args, invalid_state, issue, missing, page, text, Pca, Place};
use mcle_sdk::CloudError;
use serde_json::{json, Value};

const DAY: f64 = 86_400.0;

/// The members of a stored authority that `Describe` and `List` report.
const REPORTED: [&str; 14] = [
    "Arn",
    "OwnerAccount",
    "CreatedAt",
    "LastStateChangeAt",
    "Type",
    "Serial",
    "Status",
    "NotBefore",
    "NotAfter",
    "CertificateAuthorityConfiguration",
    "RevocationConfiguration",
    "RestorableUntil",
    "KeyStorageSecurityStandard",
    "UsageMode",
];

/// Revocation lists and OCSP responders are not served, so neither can be turned on.
fn revocation(v: &Value) -> Result<(), CloudError> {
    for member in ["CrlConfiguration", "OcspConfiguration"] {
        if v[member]["Enabled"] == true {
            return Err(invalid_args(format!("MCLE does not support {member}")));
        }
    }
    Ok(())
}

fn view(record: &Value) -> Value {
    let mut out = json!({});
    for name in REPORTED {
        if !record[name].is_null() {
            out[name] = record[name].clone();
        }
    }
    out
}

fn tags(given: &Value, mut all: Vec<Value>) -> Result<Value, CloudError> {
    for tag in given.as_array().into_iter().flatten() {
        let key = text(&tag["Key"]);
        if key.is_empty() || key.starts_with("aws:") {
            return Err(error("InvalidTagException", "Invalid tag key"));
        }
        all.retain(|t| t["Key"] != tag["Key"]);
        all.push(tag.clone());
    }
    if all.len() > 50 {
        return Err(error("TooManyTagsException", "At most 50 tags"));
    }
    Ok(json!(all))
}

impl Pca {
    /// The authority an ARN names, if it exists and its restore window has not passed.
    pub(crate) fn authority(
        &self,
        place: &Place,
        arn: &Value,
    ) -> Result<(String, Value), CloudError> {
        let arn = text(arn);
        let Some(id) = arn.strip_prefix(&place.arn("")) else {
            return Err(error("InvalidArnException", format!("Invalid ARN {arn}")));
        };
        let key = place.key(id);
        match self.authorities.get(&place.sb, &key) {
            Some(a) if a["RestorableUntil"].as_f64().is_none_or(|t| t > self.now()) => Ok((key, a)),
            _ => Err(missing(format!("Could not find {arn}"))),
        }
    }

    /// An authority that is not deleted.
    pub(crate) fn live(&self, place: &Place, arn: &Value) -> Result<(String, Value), CloudError> {
        let (key, a) = self.authority(place, arn)?;
        match a["Status"] == "DELETED" {
            true => Err(invalid_state("The certificate authority is deleted")),
            false => Ok((key, a)),
        }
    }

    pub(crate) fn create(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let kind = text(&b["CertificateAuthorityType"]);
        if kind != "ROOT" && kind != "SUBORDINATE" {
            return Err(invalid_args(
                "CertificateAuthorityType must be ROOT or SUBORDINATE",
            ));
        }
        let config = &b["CertificateAuthorityConfiguration"];
        if !config["CsrExtensions"].is_null() {
            return Err(invalid_args("MCLE does not support CsrExtensions"));
        }
        revocation(&b["RevocationConfiguration"])?;
        let usage = b["UsageMode"].as_str().unwrap_or("GENERAL_PURPOSE");
        if !["GENERAL_PURPOSE", "SHORT_LIVED_CERTIFICATE"].contains(&usage) {
            return Err(invalid_args("Invalid UsageMode"));
        }
        let (spec, key_type) = issue::key_algorithm(text(&config["KeyAlgorithm"]))?;
        let signing = issue::signature(text(&config["SigningAlgorithm"]), key_type)?;
        let subject = issue::subject_attributes(&config["Subject"])?;
        let tags = tags(&b["Tags"], Vec::new())?;

        let _guard = self.lock();
        let token = text(&b["IdempotencyToken"]);
        let existing = self
            .authorities
            .list(&place.sb, &place.key(""))
            .into_iter()
            .find(|(_, a)| {
                !token.is_empty()
                    && a["_token"] == token
                    && a["CertificateAuthorityConfiguration"] == *config
            });
        if let Some((_, a)) = existing {
            return Ok(json!({"CertificateAuthorityArn": a["Arn"]}));
        }
        let id = self.host.ids.uuid().to_string();
        let arn = place.arn(&id);
        let key_pem = issue::new_key(&self.kms, spec)?;
        let csr = issue::signing_request(&subject, &key_pem, signing)?;
        let now = self.now();
        let record = json!({
            "Arn": arn, "OwnerAccount": place.account, "CreatedAt": now,
            "LastStateChangeAt": now, "Type": kind, "Status": "PENDING_CERTIFICATE",
            "CertificateAuthorityConfiguration": config,
            "RevocationConfiguration": b["RevocationConfiguration"],
            "KeyStorageSecurityStandard": b["KeyStorageSecurityStandard"]
                .as_str().unwrap_or("FIPS_140_2_LEVEL_3_OR_HIGHER"),
            "UsageMode": usage, "_key": key_pem, "_csr": csr, "_tags": tags,
            "_permissions": [], "_token": token,
        });
        self.authorities.put(&place.sb, &place.key(&id), &record)?;
        Ok(json!({ "CertificateAuthorityArn": arn }))
    }

    pub(crate) fn describe(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let (_, a) = self.authority(place, &b["CertificateAuthorityArn"])?;
        Ok(json!({"CertificateAuthority": view(&a)}))
    }

    pub(crate) fn list(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        // Nothing here is shared with other accounts.
        let shared = b["ResourceOwner"] == "OTHER_ACCOUNTS";
        let now = self.now();
        let items = self
            .authorities
            .list(&place.sb, &place.key(""))
            .into_iter()
            .filter(|(_, a)| !shared && a["RestorableUntil"].as_f64().is_none_or(|t| t > now))
            .map(|(k, a)| (k, view(&a)))
            .collect();
        page(b, "CertificateAuthorities", items)
    }

    pub(crate) fn update(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        revocation(&b["RevocationConfiguration"])?;
        let _guard = self.lock();
        let (key, mut a) = self.live(place, &b["CertificateAuthorityArn"])?;
        if let Some(status) = b["Status"].as_str() {
            if status != "ACTIVE" && status != "DISABLED" {
                return Err(invalid_args("Status must be ACTIVE or DISABLED"));
            }
            // The wording is what the Terraform provider expects before a delete.
            if a["_certificate"].is_null() {
                return Err(invalid_state(
                    "The certificate authority must be in the ACTIVE or DISABLED state to be updated",
                ));
            }
            a["Status"] = json!(status);
            a["LastStateChangeAt"] = json!(self.now());
        }
        if !b["RevocationConfiguration"].is_null() {
            a["RevocationConfiguration"] = b["RevocationConfiguration"].clone();
        }
        self.authorities.put(&place.sb, &key, &a)?;
        Ok(json!({}))
    }

    pub(crate) fn delete(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let days = match &b["PermanentDeletionTimeInDays"] {
            Value::Null => 30,
            v => v
                .as_u64()
                .filter(|d| (7..=30).contains(d))
                .ok_or_else(|| invalid_args("PermanentDeletionTimeInDays must be 7 to 30"))?,
        };
        let _guard = self.lock();
        let (key, mut a) = self.live(place, &b["CertificateAuthorityArn"])?;
        if a["Status"] == "ACTIVE" {
            return Err(invalid_state("Disable the certificate authority first"));
        }
        a["_restore"] = a["Status"].clone();
        a["Status"] = json!("DELETED");
        a["LastStateChangeAt"] = json!(self.now());
        a["RestorableUntil"] = json!(self.now() + days as f64 * DAY);
        self.authorities.put(&place.sb, &key, &a)?;
        Ok(json!({}))
    }

    pub(crate) fn restore(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (key, mut a) = self.authority(place, &b["CertificateAuthorityArn"])?;
        if a["Status"] != "DELETED" {
            return Err(invalid_state("The certificate authority is not deleted"));
        }
        // One that could issue comes back disabled.
        a["Status"] = match a["_restore"].as_str() {
            Some("PENDING_CERTIFICATE") => json!("PENDING_CERTIFICATE"),
            _ => json!("DISABLED"),
        };
        a["LastStateChangeAt"] = json!(self.now());
        if let Some(all) = a.as_object_mut() {
            all.remove("RestorableUntil");
            all.remove("_restore");
        }
        self.authorities.put(&place.sb, &key, &a)?;
        Ok(json!({}))
    }

    pub(crate) fn tag(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (key, mut a) = self.live(place, &b["CertificateAuthorityArn"])?;
        let old = a["_tags"].as_array().cloned().unwrap_or_default();
        a["_tags"] = tags(&b["Tags"], old)?;
        self.authorities.put(&place.sb, &key, &a)?;
        Ok(json!({}))
    }

    pub(crate) fn untag(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (key, mut a) = self.live(place, &b["CertificateAuthorityArn"])?;
        if let Some(all) = a["_tags"].as_array_mut() {
            for tag in b["Tags"].as_array().into_iter().flatten() {
                // A value, where given, must match too.
                all.retain(|t| {
                    t["Key"] != tag["Key"]
                        || (!tag["Value"].is_null() && t["Value"] != tag["Value"])
                });
            }
        }
        self.authorities.put(&place.sb, &key, &a)?;
        Ok(json!({}))
    }

    pub(crate) fn list_tags(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let (_, a) = self.authority(place, &b["CertificateAuthorityArn"])?;
        let items = a["_tags"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| (text(&t["Key"]).to_string(), t.clone()))
            .collect::<std::collections::BTreeMap<_, _>>();
        page(b, "Tags", items.into_iter().collect())
    }

    pub(crate) fn create_permission(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        if b["Principal"] != "acm.amazonaws.com" {
            return Err(invalid_args("The principal must be acm.amazonaws.com"));
        }
        let actions = b["Actions"].as_array().filter(|a| !a.is_empty());
        let actions = actions.ok_or_else(|| invalid_args("Actions are required"))?;
        let _guard = self.lock();
        let (key, mut a) = self.live(place, &b["CertificateAuthorityArn"])?;
        let source = b["SourceAccount"].as_str().unwrap_or(&place.account);
        let mut all = a["_permissions"].as_array().cloned().unwrap_or_default();
        if all
            .iter()
            .any(|p| p["Principal"] == b["Principal"] && p["SourceAccount"] == source)
        {
            return Err(error(
                "PermissionAlreadyExistsException",
                "The permission already exists",
            ));
        }
        all.push(json!({
            "CertificateAuthorityArn": a["Arn"], "CreatedAt": self.now(),
            "Principal": b["Principal"], "SourceAccount": source, "Actions": actions,
        }));
        a["_permissions"] = json!(all);
        self.authorities.put(&place.sb, &key, &a)?;
        Ok(json!({}))
    }

    pub(crate) fn delete_permission(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (key, mut a) = self.live(place, &b["CertificateAuthorityArn"])?;
        let source = b["SourceAccount"].as_str().unwrap_or(&place.account);
        let mut all = a["_permissions"].as_array().cloned().unwrap_or_default();
        let before = all.len();
        all.retain(|p| p["Principal"] != b["Principal"] || p["SourceAccount"] != source);
        if all.len() == before {
            return Err(missing("The permission does not exist"));
        }
        a["_permissions"] = json!(all);
        self.authorities.put(&place.sb, &key, &a)?;
        Ok(json!({}))
    }

    pub(crate) fn list_permissions(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let (_, a) = self.live(place, &b["CertificateAuthorityArn"])?;
        let items = a["_permissions"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|p| {
                let key = format!("{}/{}", text(&p["Principal"]), text(&p["SourceAccount"]));
                (key, p.clone())
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        page(b, "Permissions", items.into_iter().collect())
    }
}
