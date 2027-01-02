//! Backup vaults and their access policies.

use crate::{add_tags, error, invalid, listing, missing, text, Backup, Record};
use mcle_sdk::{CloudError, OpInput, RequestContext};
use serde_json::{json, Value};

const KIND: &str = "vault";

impl Backup {
    pub(crate) fn vault(&self, ctx: &RequestContext, name: &str) -> Result<Record, CloudError> {
        self.get(ctx, KIND, name)
            .ok_or_else(|| missing("Backup vault", name))
    }

    pub(crate) fn points_in(&self, ctx: &RequestContext, vault: &str) -> usize {
        self.all(ctx, "point")
            .iter()
            .filter(|(_, p)| p.view["BackupVaultName"] == vault)
            .count()
    }

    fn vault_view(&self, ctx: &RequestContext, r: &Record) -> Value {
        let mut out = r.view.clone();
        out["NumberOfRecoveryPoints"] =
            json!(self.points_in(ctx, text(&r.view["BackupVaultName"])));
        out
    }

    fn create_vault(
        &self,
        ctx: &RequestContext,
        name: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let valid = (2..=50).contains(&name.len())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c));
        if !valid {
            return Err(invalid(
                "a vault name is 2 to 50 letters, digits, dashes and underscores",
            ));
        }
        if self.get(ctx, KIND, name).is_some() {
            return Err(error(
                "AlreadyExistsException",
                format!("a backup vault named {name} already exists"),
            ));
        }
        let arn = Self::arn(ctx, &format!("backup-vault:{name}"));
        let key = match b["EncryptionKeyArn"].as_str() {
            Some(key) => key.to_string(),
            None => {
                let (account, region) = crate::location(ctx);
                format!("arn:aws:kms:{region}:{account}:alias/aws/backup")
            }
        };
        let now = self.now();
        let mut r = Record {
            view: json!({
                "BackupVaultName": name, "BackupVaultArn": arn, "EncryptionKeyArn": key,
                "CreationDate": now, "CreatorRequestId": b["CreatorRequestId"],
                "VaultType": "BACKUP_VAULT", "Locked": false,
            }),
            ..Record::default()
        };
        add_tags(&mut r.tags, &b["BackupVaultTags"])?;
        self.put(ctx, KIND, name, &r)?;
        Ok(json!({ "BackupVaultName": name, "BackupVaultArn": arn, "CreationDate": now }))
    }

    pub(crate) fn vault_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Option<Result<Value, CloudError>> {
        let name = input.param("BackupVaultName").unwrap_or_default();
        Some(match op {
            "CreateBackupVault" => self.create_vault(ctx, name, &input.body),
            "DescribeBackupVault" => self.vault(ctx, name).map(|r| self.vault_view(ctx, &r)),
            "ListBackupVaults" => {
                let items = self
                    .all(ctx, KIND)
                    .into_iter()
                    .map(|(k, r)| (k, self.vault_view(ctx, &r)))
                    .collect();
                listing(input, "BackupVaultList", items)
            }
            "DeleteBackupVault" => self.vault(ctx, name).and_then(|_| {
                if self.points_in(ctx, name) > 0 {
                    return Err(error(
                        "InvalidRequestException",
                        "Backup vault cannot be deleted because it contains recovery points",
                    ));
                }
                self.delete(ctx, KIND, name);
                Ok(json!({}))
            }),
            "PutBackupVaultAccessPolicy" => self.put_policy(ctx, name, &input.body),
            "GetBackupVaultAccessPolicy" => self.vault(ctx, name).and_then(|r| {
                let policy = r
                    .settings
                    .get("policy")
                    .ok_or_else(|| missing("Access policy of", name))?;
                Ok(json!({
                    "BackupVaultName": name, "BackupVaultArn": r.view["BackupVaultArn"],
                    "Policy": policy,
                }))
            }),
            "DeleteBackupVaultAccessPolicy" => self.vault(ctx, name).and_then(|mut r| {
                r.settings.remove("policy");
                self.put(ctx, KIND, name, &r)?;
                Ok(json!({}))
            }),
            _ => return None,
        })
    }

    fn put_policy(&self, ctx: &RequestContext, name: &str, b: &Value) -> Result<Value, CloudError> {
        let mut r = self.vault(ctx, name)?;
        let policy = text(&b["Policy"]);
        let parsed: Option<Value> = serde_json::from_str(policy).ok();
        if parsed.is_none_or(|p| p["Statement"].is_null()) {
            return Err(invalid("Policy is not a policy document"));
        }
        r.settings.insert("policy".into(), json!(policy));
        self.put(ctx, KIND, name, &r)?;
        Ok(json!({}))
    }
}
