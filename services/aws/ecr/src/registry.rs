//! Registry-wide settings, lifecycle policy previews, image scans and `UntagResource`. MCLE has
//! no vulnerability scanner and does not replicate, so scans fail and replication rules are
//! refused.

use crate::{err, invalid, scope, secs, text, Ecr};
use mcle_engine_registry::Image;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, CrudRecord, RequestContext};
use serde_json::{json, Value};
use std::collections::HashSet;

const REGISTRY: &str = "ecr-registry";
const SCANS: &str = "ecr-scans";
const NO_SCANNER: &str = "MCLE has no vulnerability scanner.";

fn validation(msg: &str) -> CloudError {
    err(ErrorKind::InvalidArgument, "ValidationException", msg)
}

fn list(v: &Value) -> Vec<Value> {
    v.as_array().cloned().unwrap_or_default()
}

/// Whether `tag` matches `pattern`, in which `*` stands for any run of characters.
fn glob(pattern: &str, tag: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == tag,
        Some((head, rest)) => tag.strip_prefix(head).is_some_and(|t| {
            (0..=t.len())
                .filter(|i| t.is_char_boundary(*i))
                .any(|i| glob(rest, &t[i..]))
        }),
    }
}

struct Rule {
    priority: u64,
    status: String,
    prefixes: Vec<String>,
    patterns: Vec<String>,
    /// Images kept by `imageCountMoreThan`.
    keep: Option<usize>,
    /// Age in days past which `sinceImagePushed` expires.
    age: Option<u64>,
}

impl Rule {
    fn selects(&self, image: &Image) -> bool {
        match self.status.as_str() {
            "untagged" => image.tags.is_empty(),
            "tagged" => {
                !image.tags.is_empty()
                    && self
                        .prefixes
                        .iter()
                        .all(|p| image.tags.iter().any(|t| t.starts_with(p.as_str())))
                    && self
                        .patterns
                        .iter()
                        .all(|p| image.tags.iter().any(|t| glob(p, t)))
            }
            _ => true,
        }
    }
}

/// The rules of a lifecycle policy, highest priority first.
fn rules(policy: &str) -> Result<Vec<Rule>, CloudError> {
    let bad = |m: &str| invalid(&format!("Invalid lifecycle policy: {m}"));
    let v: Value = serde_json::from_str(policy).map_err(|_| bad("it is not JSON"))?;
    let strings = |v: &Value| -> Vec<String> {
        list(v)
            .iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect()
    };
    let mut out = Vec::new();
    for r in list(&v["rules"]) {
        let s = &r["selection"];
        let priority = r["rulePriority"]
            .as_u64()
            .filter(|p| *p > 0)
            .ok_or_else(|| bad("rulePriority"))?;
        let status = s["tagStatus"].as_str().unwrap_or_default().to_string();
        if !matches!(status.as_str(), "tagged" | "untagged" | "any") {
            return Err(bad("tagStatus"));
        }
        let (prefixes, patterns) = (strings(&s["tagPrefixList"]), strings(&s["tagPatternList"]));
        if status == "tagged" && prefixes.is_empty() == patterns.is_empty() {
            return Err(bad("a tagged rule takes tagPrefixList or tagPatternList"));
        }
        if r["action"]["type"] != "expire" {
            return Err(bad("MCLE previews expire actions only"));
        }
        let count = s["countNumber"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or_else(|| bad("countNumber"))?;
        let (keep, age) = match s["countType"].as_str() {
            Some("imageCountMoreThan") => (Some(count as usize), None),
            Some("sinceImagePushed") if s["countUnit"] == "days" => (None, Some(count)),
            _ => return Err(bad("countType")),
        };
        out.push(Rule {
            priority,
            status,
            prefixes,
            patterns,
            keep,
            age,
        });
    }
    out.sort_by_key(|r| r.priority);
    if out.is_empty() || out.windows(2).any(|w| w[0].priority == w[1].priority) {
        return Err(bad("rules need distinct priorities"));
    }
    if out[..out.len() - 1].iter().any(|r| r.status == "any") {
        return Err(bad("a rule for any tag status comes last"));
    }
    Ok(out)
}

impl Ecr {
    fn setting(&self, ctx: &RequestContext, name: &str) -> Option<Value> {
        let (account, region) = scope(ctx);
        self.host.state.get(
            REGISTRY,
            &ctx.sandbox,
            &format!("{account}/{region}/{name}"),
        )
    }

    fn set_setting(&self, ctx: &RequestContext, name: &str, value: Value) {
        let (account, region) = scope(ctx);
        self.host.state.put(
            REGISTRY,
            &ctx.sandbox,
            &format!("{account}/{region}/{name}"),
            value,
        );
    }

    fn record(&self, ctx: &RequestContext, name: &str) -> Option<CrudRecord> {
        let (account, region) = scope(ctx);
        self.generic.engine().get(
            &ctx.sandbox,
            "repository",
            &format!("{account}/{region}/{name}"),
        )
    }

    /// The images `policy` would expire, each with the priority of the rule that does.
    fn expiring(
        &self,
        ctx: &RequestContext,
        repo: &str,
        policy: &str,
    ) -> Result<Vec<Value>, CloudError> {
        let mut images = self
            .images
            .images(&ctx.sandbox, repo)
            .map_err(|e| invalid(&e.message()))?;
        images.sort_by_key(|i| std::cmp::Reverse(i.pushed));
        let now = self.host.clock.now();
        // An image a rule selects is out of reach of the rules after it, expired or not.
        let mut claimed = HashSet::new();
        let mut out = Vec::new();
        for rule in rules(policy)? {
            let mut kept = 0;
            for image in &images {
                if claimed.contains(&image.digest) || !rule.selects(image) {
                    continue;
                }
                claimed.insert(image.digest.clone());
                let expired = match (rule.keep, rule.age) {
                    (Some(keep), _) => {
                        kept += 1;
                        kept > keep
                    }
                    (_, Some(days)) => {
                        (now - image.pushed).whole_days() >= i64::try_from(days).unwrap_or(i64::MAX)
                    }
                    _ => false,
                };
                if expired {
                    out.push(json!({
                        "imageDigest": image.digest, "imageTags": image.tags,
                        "imagePushedAt": secs(image.pushed), "action": {"type": "EXPIRE"},
                        "appliedRulePriority": rule.priority,
                    }));
                }
            }
        }
        Ok(out)
    }

    fn preview(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let repo = self.repo(ctx, b)?;
        let registry = Self::registry(ctx, b);
        let key = format!("preview/{repo}");
        if op == "StartLifecyclePolicyPreview" {
            let policy = text(b, "lifecyclePolicyText")
                .map(str::to_string)
                .or_else(|| {
                    self.record(ctx, &repo)
                        .and_then(|r| r.body["lifecyclePolicyText"].as_str().map(str::to_string))
                })
                .ok_or_else(|| {
                    err(
                        ErrorKind::NotFound,
                        "LifecyclePolicyNotFoundException",
                        "Lifecycle policy does not exist",
                    )
                })?;
            let results = self.expiring(ctx, &repo, &policy)?;
            self.set_setting(ctx, &key, json!({"policy": policy, "results": results}));
            return Ok(json!({
                "registryId": registry, "repositoryName": repo,
                "lifecyclePolicyText": policy, "status": "IN_PROGRESS",
            }));
        }
        let held = self.setting(ctx, &key).ok_or_else(|| {
            err(
                ErrorKind::NotFound,
                "LifecyclePolicyPreviewNotFoundException",
                "There is no dry run for the repository.",
            )
        })?;
        let mut results = list(&held["results"]);
        let wanted = list(&b["imageIds"]);
        if !wanted.is_empty() {
            results.retain(|r| {
                wanted.iter().any(|id| {
                    text(id, "imageDigest").is_none_or(|d| r["imageDigest"] == d)
                        && text(id, "imageTag")
                            .is_none_or(|t| list(&r["imageTags"]).iter().any(|x| x == t))
                })
            });
        }
        match b["filter"]["tagStatus"].as_str() {
            Some("TAGGED") => results.retain(|r| !list(&r["imageTags"]).is_empty()),
            Some("UNTAGGED") => results.retain(|r| list(&r["imageTags"]).is_empty()),
            _ => {}
        }
        let total = results.len();
        let max = b["maxResults"].as_u64().unwrap_or(100).clamp(1, 100) as usize;
        let start: usize = match text(b, "nextToken") {
            Some(t) => t.parse().map_err(|_| invalid("Invalid token."))?,
            None => 0,
        };
        let mut out = json!({
            "registryId": registry, "repositoryName": repo, "status": "COMPLETE",
            "lifecyclePolicyText": held["policy"],
            "previewResults": results.into_iter().skip(start).take(max).collect::<Vec<_>>(),
            "summary": {"expiringImageTotalCount": total},
        });
        if start + max < total {
            out["nextToken"] = json!((start + max).to_string());
        }
        Ok(out)
    }

    fn scan(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let repo = self.repo(ctx, b)?;
        let images = self
            .images
            .images(&ctx.sandbox, &repo)
            .map_err(|e| invalid(&e.message()))?;
        let image = Self::find(&images, &b["imageId"]).ok_or_else(|| {
            err(
                ErrorKind::NotFound,
                "ImageNotFoundException",
                "Requested image not found",
            )
        })?;
        let key = format!("{repo}/{}", image.digest);
        let status = json!({"status": "FAILED", "description": NO_SCANNER});
        if op == "StartImageScan" {
            self.host
                .state
                .put(SCANS, &ctx.sandbox, &key, status.clone());
        } else if self.host.state.get(SCANS, &ctx.sandbox, &key).is_none() {
            return Err(err(
                ErrorKind::NotFound,
                "ScanNotFoundException",
                "The image has not been scanned.",
            ));
        }
        Ok(json!({
            "registryId": Self::registry(ctx, b), "repositoryName": repo,
            "imageId": b["imageId"], "imageScanStatus": status,
        }))
    }

    fn scanning(&self, ctx: &RequestContext) -> Value {
        self.setting(ctx, "scanning")
            .unwrap_or_else(|| json!({"scanType": "BASIC", "rules": []}))
    }

    fn repository_scanning(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let names = list(&b["repositoryNames"]);
        if names.is_empty() || names.len() > 25 {
            return Err(validation("repositoryNames takes 1 to 25 names."));
        }
        let rules = list(&self.scanning(ctx)["rules"]);
        let (mut found, mut failures) = (Vec::new(), Vec::new());
        for name in names.iter().filter_map(Value::as_str) {
            let Some(rec) = self.record(ctx, name) else {
                failures.push(json!({"repositoryName": name,
                    "failureCode": "REPOSITORY_NOT_FOUND",
                    "failureReason": "The repository does not exist."}));
                continue;
            };
            let applied: Vec<Value> = rules
                .iter()
                .filter(|r| r["scanFrequency"] == "SCAN_ON_PUSH")
                .flat_map(|r| list(&r["repositoryFilters"]))
                .filter(|f| {
                    let pattern = f["filter"].as_str().unwrap_or_default();
                    // A filter without a wildcard matches names that contain it.
                    if pattern.contains('*') {
                        glob(pattern, name)
                    } else {
                        name.contains(pattern)
                    }
                })
                .collect();
            let own = rec.body["imageScanningConfiguration"]["scanOnPush"] == true;
            let on_push = own || !applied.is_empty();
            found.push(json!({
                "repositoryArn": rec.body["repositoryArn"], "repositoryName": name,
                "scanOnPush": on_push,
                "scanFrequency": if on_push { "SCAN_ON_PUSH" } else { "MANUAL" },
                "appliedScanFilters": applied,
            }));
        }
        Ok(json!({"scanningConfigurations": found, "failures": failures}))
    }

    fn untag(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let arn = text(b, "resourceArn").unwrap_or_default();
        let (account, region) = scope(ctx);
        let prefix = format!(":ecr:{region}:{account}:repository/");
        let name = arn.split_once(&prefix).map(|(_, n)| n);
        let rec = name.and_then(|n| self.record(ctx, n)).ok_or_else(|| {
            err(
                ErrorKind::NotFound,
                "RepositoryNotFoundException",
                "The repository does not exist.",
            )
        })?;
        let keys = list(&b["tagKeys"]);
        if keys.is_empty() {
            return Err(err(
                ErrorKind::InvalidArgument,
                "InvalidTagParameterException",
                "tagKeys is required.",
            ));
        }
        let mut body = rec.body.clone();
        if let Some(tags) = body["tags"].as_array_mut() {
            tags.retain(|t| !keys.contains(&t["Key"]));
        }
        self.generic.engine().replace(&ctx.sandbox, rec, body)?;
        Ok(json!({}))
    }

    /// The operations of this module; `None` for any other.
    pub(crate) fn registry_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Option<Value>, CloudError> {
        let account = scope(ctx).0;
        let policy_missing = || {
            err(
                ErrorKind::NotFound,
                "RegistryPolicyNotFoundException",
                "Registry policy does not exist.",
            )
        };
        let out = match op {
            "PutRegistryPolicy" => {
                let policy = text(b, "policyText")
                    .filter(|p| serde_json::from_str::<Value>(p).is_ok_and(|v| v.is_object()))
                    .ok_or_else(|| validation("policyText must be a policy document."))?;
                self.set_setting(ctx, "policy", json!(policy));
                json!({"registryId": account, "policyText": policy})
            }
            "GetRegistryPolicy" => {
                let policy = self.setting(ctx, "policy").ok_or_else(policy_missing)?;
                json!({"registryId": account, "policyText": policy})
            }
            "DeleteRegistryPolicy" => {
                let policy = self.setting(ctx, "policy").ok_or_else(policy_missing)?;
                let (account_, region) = scope(ctx);
                self.host.state.delete(
                    REGISTRY,
                    &ctx.sandbox,
                    &format!("{account_}/{region}/policy"),
                );
                json!({"registryId": account, "policyText": policy})
            }
            "DescribeRegistry" => {
                json!({"registryId": account, "replicationConfiguration": {"rules": []}})
            }
            "PutReplicationConfiguration" => {
                if !list(&b["replicationConfiguration"]["rules"]).is_empty() {
                    return Err(validation("MCLE does not replicate images."));
                }
                json!({"replicationConfiguration": {"rules": []}})
            }
            "PutRegistryScanningConfiguration" => {
                let kind = text(b, "scanType").unwrap_or("BASIC");
                if kind != "BASIC" {
                    return Err(validation("MCLE keeps BASIC scanning configurations only."));
                }
                let value = json!({"scanType": kind, "rules": list(&b["rules"])});
                for rule in list(&value["rules"]) {
                    if !matches!(
                        rule["scanFrequency"].as_str(),
                        Some("SCAN_ON_PUSH" | "MANUAL")
                    ) {
                        return Err(validation("BASIC scanning is SCAN_ON_PUSH or MANUAL."));
                    }
                }
                self.set_setting(ctx, "scanning", value.clone());
                json!({"registryScanningConfiguration": value})
            }
            "GetRegistryScanningConfiguration" => {
                json!({"registryId": account, "scanningConfiguration": self.scanning(ctx)})
            }
            "BatchGetRepositoryScanningConfiguration" => self.repository_scanning(ctx, b)?,
            "StartLifecyclePolicyPreview" | "GetLifecyclePolicyPreview" => {
                self.preview(ctx, op, b)?
            }
            "StartImageScan" | "DescribeImageScanFindings" => self.scan(ctx, op, b)?,
            "UntagResource" => self.untag(ctx, b)?,
            _ => return Ok(None),
        };
        Ok(Some(out))
    }
}
