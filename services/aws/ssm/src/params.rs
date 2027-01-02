use crate::Ssm;
use base64::Engine as _;
use mcle_cloud_aws::amis;
use mcle_engine_config::{ConfigError, Item, Precondition, Put, Revision, Selector};
use mcle_engine_kms::KeySpec;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, RequestContext, Scope};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use time::OffsetDateTime;

const MAX_VERSIONS: usize = 100;
const MANAGED_KEY: &str = "alias/aws/ssm";
const SECRET_REF: &str = "/aws/reference/secretsmanager/";

fn err(kind: ErrorKind, code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg).with_code(code)
}

fn validation(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::InvalidArgument, "ValidationException", msg)
}

fn not_found() -> CloudError {
    err(ErrorKind::NotFound, "ParameterNotFound", "")
}

fn version_not_found(name: &str, sel: &str) -> CloudError {
    err(
        ErrorKind::InvalidArgument,
        "ParameterVersionNotFound",
        format!("Systems Manager could not find version {sel} of {name}."),
    )
}

fn engine_error(e: ConfigError) -> CloudError {
    match e {
        ConfigError::NotFound => not_found(),
        ConfigError::PreconditionFailed => err(
            ErrorKind::AlreadyExists,
            "ParameterAlreadyExists",
            "The parameter already exists. To overwrite this value, set the overwrite option in the request to true.",
        ),
        ConfigError::HistoryFull => err(
            ErrorKind::InvalidArgument,
            "ParameterMaxVersionLimitExceeded",
            "You attempted to create a new version by calling the PutParameter API with the overwrite flag, but the oldest version has a label. Remove the label or delete the parameter.",
        ),
        ConfigError::NoSuchVersion => err(ErrorKind::InvalidArgument, "ParameterVersionNotFound", ""),
        ConfigError::Locked | ConfigError::Exists => validation("Conflict"),
        ConfigError::Store(m) => CloudError::internal(m),
    }
}

fn epoch(t: OffsetDateTime) -> Value {
    json!(t.unix_timestamp_nanos() as f64 / 1e9)
}

fn s<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect()
}

fn page(input: &OpInput, max: usize, default: usize) -> Result<(usize, usize), CloudError> {
    let n = input.body["MaxResults"]
        .as_u64()
        .map_or(default, |n| n as usize);
    if n == 0 || n > max {
        return Err(validation(format!(
            "1 validation error detected: Value '{n}' at 'maxResults' failed to satisfy constraint: Member must have value less than or equal to {max}"
        )));
    }
    let start = match s(&input.body, "NextToken") {
        Some(t) => t.parse().map_err(|_| {
            err(
                ErrorKind::InvalidArgument,
                "InvalidNextToken",
                "The specified token isn't valid.",
            )
        })?,
        None => 0,
    };
    Ok((start, n))
}

fn paged(items: Vec<Value>, start: usize, n: usize, field: &str) -> Value {
    let end = (start + n).min(items.len());
    let mut out = json!({ field: items.get(start..end).unwrap_or_default() });
    if end < items.len() {
        out["NextToken"] = json!(end.to_string());
    }
    out
}

/// Name rules: up to 15 levels, no reserved prefix, a leading `/` for any hierarchy.
fn check_name(name: &str) -> Result<(), CloudError> {
    if name.is_empty() || name.len() > 2048 {
        return Err(validation(
            "Parameter name must be between 1 and 2048 characters.",
        ));
    }
    let bare = name.trim_start_matches('/').to_ascii_lowercase();
    if bare.starts_with("aws") || bare.starts_with("ssm") {
        return Err(validation(
            "No access to reserved parameter name: aws or ssm (case-insensitive) prefix.",
        ));
    }
    if name.contains('/') && !name.starts_with('/') {
        return Err(validation(
            "Parameter name: can't be prefixed with \"aws\" or \"ssm\" (case-insensitive). If formed as a path, it can consist of sub-paths divided by slash symbol; each sub-path can be formed as a mix of letters, numbers and the following 3 symbols .-_",
        ));
    }
    if name.matches('/').count() > 15 {
        return Err(err(
            ErrorKind::InvalidArgument,
            "HierarchyLevelLimitExceededException",
            "A hierarchy can have a maximum of 15 levels.",
        ));
    }
    let ok = |c: char| c.is_ascii_alphanumeric() || "_.-/".contains(c);
    if !name.chars().all(ok) {
        return Err(validation("Parameter name: invalid characters."));
    }
    Ok(())
}

fn label_ok(l: &str) -> bool {
    let low = l.to_ascii_lowercase();
    !l.is_empty()
        && l.len() <= 100
        && !low.starts_with("aws")
        && !low.starts_with("ssm")
        && !l.starts_with(|c: char| c.is_ascii_digit())
        && l.chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// `name`, `name:3` or `name:label`.
fn split_selector(name: &str) -> (&str, Option<&str>) {
    match name.rsplit_once(':') {
        Some((n, sel)) if !n.is_empty() => (n, Some(sel)),
        _ => (name, None),
    }
}

fn tags_of(v: &Value) -> BTreeMap<String, String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| Some((s(t, "Key")?.to_string(), s(t, "Value")?.to_string())))
        .collect()
}

impl Ssm {
    fn scope(ctx: &RequestContext) -> (String, String) {
        match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        }
    }

    fn prefix(ctx: &RequestContext) -> String {
        let (account, region) = Self::scope(ctx);
        format!("aws/{account}/{region}|")
    }

    fn key(ctx: &RequestContext, name: &str) -> String {
        format!("{}{name}", Self::prefix(ctx))
    }

    fn arn(ctx: &RequestContext, name: &str) -> String {
        let (account, region) = Self::scope(ctx);
        let path = name.strip_prefix('/').unwrap_or(name);
        format!("arn:aws:ssm:{region}:{account}:parameter/{path}")
    }

    fn user(ctx: &RequestContext) -> String {
        let (account, _) = Self::scope(ctx);
        if ctx.principal.id.starts_with("arn:") {
            ctx.principal.id.clone()
        } else {
            format!("arn:aws:iam::{account}:root")
        }
    }

    /// The parameter's item, moving one created before parameters had versions (a CRUD
    /// record) into the engine.
    fn item(&self, ctx: &RequestContext, name: &str) -> Option<Item> {
        let key = Self::key(ctx, name);
        if let Some(i) = self.params.get(&ctx.sandbox, &key).filter(Item::live) {
            return Some(i);
        }
        let (account, region) = Self::scope(ctx);
        let rec = self.generic.engine().get(
            &ctx.sandbox,
            "parameter",
            &format!("{account}/{region}/{name}"),
        )?;
        let b = &rec.body;
        let put = Put {
            value: s(b, "Value").unwrap_or_default().to_string(),
            tags: tags_of(&b["Tags"]),
            meta: json!({
                "Type": s(b, "Type").unwrap_or("String"),
                "Description": b["Description"],
                "Tier": s(b, "Tier").unwrap_or("Standard"),
                "DataType": s(b, "DataType").unwrap_or("text"),
                "AllowedPattern": b["AllowedPattern"],
                "KeyId": b["KeyId"],
                "LastModifiedUser": Self::user(ctx),
            }),
            ..Put::default()
        };
        self.params
            .put(&ctx.sandbox, &key, put, Precondition::Any, None)
            .ok()?;
        self.generic
            .engine()
            .delete(&ctx.sandbox, "parameter", &rec.id);
        self.params.get(&ctx.sandbox, &key)
    }

    fn engine_key_for(&self, ctx: &RequestContext, key_id: &str) -> Result<String, CloudError> {
        let (account, region) = Self::scope(ctx);
        if key_id == MANAGED_KEY || key_id.ends_with(":alias/aws/ssm") {
            let k = format!("aws-ssm/{account}/{region}");
            if self.keys.get(&ctx.sandbox, &k).is_none() {
                let _ = self.keys.create(&ctx.sandbox, &k, KeySpec::Symmetric, None);
            }
            return Ok(k);
        }
        let tail = key_id.rsplit_once(":key/").map_or(key_id, |(_, id)| id);
        let tail = tail.strip_prefix("key/").unwrap_or(tail);
        let k = format!("aws/{account}/{region}/{tail}");
        if self.keys.get(&ctx.sandbox, &k).is_some() {
            return Ok(k);
        }
        Err(err(
            ErrorKind::InvalidArgument,
            "InvalidKeyId",
            format!("Invalid KeyId {key_id}"),
        ))
    }

    fn seal(
        &self,
        ctx: &RequestContext,
        name: &str,
        key_id: &str,
        value: &str,
    ) -> Result<String, CloudError> {
        let k = self.engine_key_for(ctx, key_id)?;
        let aad = Self::arn(ctx, name);
        let blob = self
            .keys
            .encrypt(&ctx.sandbox, &k, None, value.as_bytes(), aad.as_bytes())
            .map_err(|e| err(ErrorKind::InvalidArgument, "InvalidKeyId", format!("{e:?}")))?;
        Ok(base64::engine::general_purpose::STANDARD.encode(blob))
    }

    fn open(&self, ctx: &RequestContext, name: &str, value: &str) -> Result<String, CloudError> {
        let blob = base64::engine::general_purpose::STANDARD
            .decode(value)
            .map_err(|_| CloudError::internal("stored SecureString is not base64"))?;
        let aad = Self::arn(ctx, name);
        let d = self
            .keys
            .decrypt(&ctx.sandbox, &blob, aad.as_bytes())
            .map_err(|e| err(ErrorKind::InvalidArgument, "InvalidKeyId", format!("{e:?}")))?;
        String::from_utf8(d.plaintext)
            .map_err(|_| CloudError::internal("SecureString is not UTF-8"))
    }

    fn param_json(
        &self,
        ctx: &RequestContext,
        name: &str,
        r: &Revision,
        decrypt: bool,
    ) -> Result<Value, CloudError> {
        let ty = s(&r.meta, "Type").unwrap_or("String");
        let value = if ty == "SecureString" && decrypt {
            self.open(ctx, name, &r.value)?
        } else {
            r.value.clone()
        };
        Ok(json!({
            "Name": name,
            "Type": ty,
            "Value": value,
            "Version": r.version,
            "LastModifiedDate": epoch(r.modified),
            "ARN": Self::arn(ctx, name),
            "DataType": s(&r.meta, "DataType").unwrap_or("text"),
        }))
    }

    fn metadata(ctx: &RequestContext, name: &str, r: &Revision) -> Value {
        let mut m = json!({
            "Name": name,
            "ARN": Self::arn(ctx, name),
            "Type": s(&r.meta, "Type").unwrap_or("String"),
            "LastModifiedDate": epoch(r.modified),
            "LastModifiedUser": r.meta["LastModifiedUser"],
            "Version": r.version,
            "Tier": s(&r.meta, "Tier").unwrap_or("Standard"),
            "Policies": [],
            "DataType": s(&r.meta, "DataType").unwrap_or("text"),
        });
        for k in ["Description", "AllowedPattern", "KeyId"] {
            if let Some(v) = r.meta.get(k).filter(|v| v.is_string()) {
                m[k] = v.clone();
            }
        }
        m
    }

    fn get_one(
        &self,
        ctx: &RequestContext,
        full: &str,
        decrypt: bool,
    ) -> Result<Value, CloudError> {
        if let Some(id) = full.strip_prefix(SECRET_REF) {
            return self.secret_reference(ctx, full, id, decrypt);
        }
        let (name, sel) = split_selector(full);
        if name.starts_with(amis::SSM_PATH) {
            return public_images(ctx)
                .into_iter()
                .find(|p| p["Name"] == name && sel.is_none())
                .ok_or_else(not_found);
        }
        let item = self.item(ctx, name).ok_or_else(not_found)?;
        let rev = match sel {
            None => item.current(),
            Some(v) if v.chars().all(|c| c.is_ascii_digit()) => {
                item.find(Selector::Version(v.parse().unwrap_or(0)))
            }
            Some(l) => item.find(Selector::Label(l)),
        }
        .ok_or_else(|| version_not_found(name, sel.unwrap_or_default()))?;
        let mut p = self.param_json(ctx, name, rev, decrypt)?;
        if let Some(sel) = sel {
            p["Selector"] = json!(format!(":{sel}"));
        }
        Ok(p)
    }

    /// `/aws/reference/secretsmanager/<secret>`: the secret's current value.
    fn secret_reference(
        &self,
        ctx: &RequestContext,
        full: &str,
        id: &str,
        decrypt: bool,
    ) -> Result<Value, CloudError> {
        if !decrypt {
            return Err(validation(
                "WithDecryption flag must be True for retrieving a Secret Manager secret.",
            ));
        }
        let (account, region) = Self::scope(ctx);
        let secret = self
            .secrets
            .get(&ctx.sandbox, &format!("{account}/{region}/{id}"));
        let v = secret
            .find(mcle_engine_secrets::Selector::Label("AWSCURRENT"))
            .filter(|_| secret.deleted.is_none())
            .and_then(|v| v.payload.clone())
            .ok_or_else(not_found)?;
        Ok(json!({
            "Name": full,
            "Type": "SecureString",
            "Value": v.get("SecretString").cloned().unwrap_or(json!("")),
            "Version": 0,
            "LastModifiedDate": epoch(self.host.clock.now()),
            "ARN": format!("arn:aws:secretsmanager:{region}:{account}:secret:{id}"),
            "DataType": "text",
            "SourceResult": json!({"Name": id}).to_string(),
        }))
    }

    fn put_parameter(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let name = s(b, "Name").unwrap_or_default();
        check_name(name)?;
        let value = s(b, "Value").ok_or_else(|| validation("Value is required."))?;
        let overwrite = b["Overwrite"].as_bool().unwrap_or(false);
        let prev = self.item(ctx, name);
        let prev_cur = prev.as_ref().and_then(Item::current);
        if prev_cur.is_some() && !overwrite {
            return Err(engine_error(ConfigError::PreconditionFailed));
        }
        if overwrite && b.get("Tags").is_some_and(|t| !t.is_null()) && prev_cur.is_some() {
            return Err(validation(
                "Invalid request: tags and overwrite can't be used together. To create a parameter with tags, please remove overwrite flag. To update tags for an existing parameter, please use AddTagsToResource or RemoveTagsFromResource.",
            ));
        }
        let old = |k: &str| {
            prev_cur
                .and_then(|r| r.meta.get(k))
                .cloned()
                .unwrap_or(Value::Null)
        };
        let ty = s(b, "Type")
            .map(str::to_string)
            .or_else(|| old("Type").as_str().map(str::to_string))
            .ok_or_else(|| {
                validation("A parameter type is required when you create a parameter.")
            })?;
        if !["String", "StringList", "SecureString"].contains(&ty.as_str()) {
            return Err(validation(format!("Invalid parameter type {ty}")));
        }
        let data_type = s(b, "DataType").unwrap_or("text");
        if !["text", "aws:ec2:image", "aws:ssm:integration"].contains(&data_type) {
            return Err(validation(format!(
                "The following data type is not supported: {data_type} (Data type names are all lowercase.)"
            )));
        }
        let mut tier = s(b, "Tier").unwrap_or("Standard").to_string();
        if tier == "Intelligent-Tiering" {
            tier = if value.len() > 4096 {
                "Advanced"
            } else {
                "Standard"
            }
            .into();
        }
        let old_tier = old("Tier");
        if old_tier == "Advanced" && tier == "Standard" && s(b, "Tier").is_some() {
            return Err(validation(
                "This parameter uses the advanced-parameter tier. You can't downgrade a parameter from the advanced-parameter tier to the standard-parameter tier.",
            ));
        }
        if old_tier == "Advanced" {
            tier = "Advanced".into();
        }
        let limit = if tier == "Advanced" { 8192 } else { 4096 };
        if value.len() > limit {
            return Err(validation(format!(
                "Parameter value exceeds the {limit}-character limit of the {tier} tier."
            )));
        }
        let mut meta = json!({
            "Type": ty,
            "Tier": tier,
            "DataType": data_type,
            "LastModifiedUser": Self::user(ctx),
        });
        for k in ["Description", "AllowedPattern"] {
            let v = b
                .get(k)
                .cloned()
                .filter(|v| !v.is_null())
                .unwrap_or_else(|| old(k));
            if !v.is_null() {
                meta[k] = v;
            }
        }
        let mut stored = value.to_string();
        if ty == "SecureString" {
            let key_id = s(b, "KeyId")
                .map(str::to_string)
                .or_else(|| old("KeyId").as_str().map(str::to_string))
                .unwrap_or_else(|| MANAGED_KEY.into());
            stored = self.seal(ctx, name, &key_id, value)?;
            meta["KeyId"] = json!(key_id);
        }
        let tags = match prev_cur {
            Some(r) => r.tags.clone(),
            None => tags_of(&b["Tags"]),
        };
        let put = Put {
            value: stored,
            tags,
            meta,
            ..Put::default()
        };
        let pre = if overwrite {
            Precondition::Any
        } else {
            Precondition::IfNoneMatch("*")
        };
        let rev = self
            .params
            .put(
                &ctx.sandbox,
                &Self::key(ctx, name),
                put,
                pre,
                Some(MAX_VERSIONS),
            )
            .map_err(engine_error)?;
        Ok(json!({"Version": rev.version, "Tier": rev.meta["Tier"]}))
    }

    fn by_path(
        &self,
        ctx: &RequestContext,
        b: &Value,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let path = s(b, "Path").unwrap_or_default();
        if !path.starts_with('/') {
            return Err(validation("The parameter doesn't meet the parameter name requirements. The parameter name must begin with a forward slash \"/\"."));
        }
        let recursive = b["Recursive"].as_bool().unwrap_or(false);
        let decrypt = b["WithDecryption"].as_bool().unwrap_or(false);
        let base = if path.ends_with('/') {
            path.to_string()
        } else {
            format!("{path}/")
        };
        let filters = b["ParameterFilters"].clone();
        let (start, n) = page(input, 10, 10)?;
        if base.starts_with(amis::SSM_PATH) {
            if !filters.is_null() {
                return Err(validation("MCLE does not filter public parameters."));
            }
            let all: Vec<Value> = public_images(ctx)
                .into_iter()
                .filter(|p| p["Name"].as_str().is_some_and(|x| x.starts_with(&base)))
                .collect();
            let more = all.len() > start + n;
            let shown: Vec<Value> = all.into_iter().skip(start).take(n).collect();
            let mut out = json!({ "Parameters": shown });
            if more {
                out["NextToken"] = json!((start + n).to_string());
            }
            return Ok(out);
        }
        let mut out = Vec::new();
        for (name, item) in self.live(ctx) {
            let Some(rest) = name.strip_prefix(&base) else {
                continue;
            };
            if rest.is_empty() || (!recursive && rest.contains('/')) {
                continue;
            }
            let Some(r) = item.current() else { continue };
            if !Self::matches(&name, &item, r, &filters, true)? {
                continue;
            }
            out.push(self.param_json(ctx, &name, r, decrypt)?);
        }
        Ok(paged(out, start, n, "Parameters"))
    }

    fn live(&self, ctx: &RequestContext) -> Vec<(String, Item)> {
        let prefix = Self::prefix(ctx);
        self.params
            .list(&ctx.sandbox, &prefix)
            .into_iter()
            .map(|(k, i)| (k[prefix.len()..].to_string(), i))
            .collect()
    }

    /// ParameterFilters and the legacy Filters of DescribeParameters.
    fn matches(
        name: &str,
        item: &Item,
        r: &Revision,
        filters: &Value,
        by_path: bool,
    ) -> Result<bool, CloudError> {
        for f in filters.as_array().into_iter().flatten() {
            let key = s(f, "Key").unwrap_or_default();
            let option = s(f, "Option").unwrap_or("Equals");
            let values = strings(&f["Values"]);
            if by_path && !["Type", "KeyId", "Label"].contains(&key) && !key.starts_with("tag:") {
                return Err(err(
                    ErrorKind::InvalidArgument,
                    "InvalidFilterKey",
                    format!("The following filter key is not valid: {key}. Valid filter keys include: [Type, KeyId, Label]."),
                ));
            }
            let field = |k: &str| s(&r.meta, k).unwrap_or_default().to_string();
            let ok = match key {
                "Name" => {
                    let n = name.trim_start_matches('/');
                    values.iter().any(|v| {
                        let v = v.trim_start_matches('/');
                        match option {
                            "BeginsWith" => n.starts_with(v),
                            "Contains" => n.contains(v),
                            _ => n == v,
                        }
                    })
                }
                "Path" => values.iter().any(|v| {
                    let base = if v.ends_with('/') {
                        v.clone()
                    } else {
                        format!("{v}/")
                    };
                    name.strip_prefix(base.as_str()).is_some_and(|rest| {
                        !rest.is_empty() && (option == "Recursive" || !rest.contains('/'))
                    })
                }),
                "Label" => values
                    .iter()
                    .any(|l| item.revisions.iter().any(|rv| rv.has(l))),
                "Type" | "KeyId" | "Tier" | "DataType" => {
                    let f = field(key);
                    values.iter().any(|v| match option {
                        "BeginsWith" => f.starts_with(v.as_str()),
                        _ => &f == v,
                    })
                }
                k if k.starts_with("tag:") => {
                    let tag = &k[4..];
                    r.tags
                        .get(tag)
                        .is_some_and(|tv| values.is_empty() || values.contains(tv))
                }
                k => {
                    return Err(err(
                        ErrorKind::InvalidArgument,
                        "InvalidFilterKey",
                        format!("The following filter key is not valid: {k}."),
                    ))
                }
            };
            if !ok {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn describe(
        &self,
        ctx: &RequestContext,
        b: &Value,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (start, n) = page(input, 50, 50)?;
        let legacy: Vec<Value> = b["Filters"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|f| json!({"Key": f["Key"], "Option": "Equals", "Values": f["Values"]}))
            .collect();
        let mut out = Vec::new();
        for (name, item) in self.live(ctx) {
            let Some(r) = item.current() else { continue };
            if !Self::matches(&name, &item, r, &b["ParameterFilters"], false)?
                || !Self::matches(&name, &item, r, &json!(legacy), false)?
            {
                continue;
            }
            out.push(Self::metadata(ctx, &name, r));
        }
        Ok(paged(out, start, n, "Parameters"))
    }

    fn history(
        &self,
        ctx: &RequestContext,
        b: &Value,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let name = s(b, "Name").unwrap_or_default();
        let decrypt = b["WithDecryption"].as_bool().unwrap_or(false);
        let item = self.item(ctx, name).ok_or_else(not_found)?;
        let (start, n) = page(input, 50, 50)?;
        let mut out = Vec::new();
        for r in &item.revisions {
            let mut h = Self::metadata(ctx, name, r);
            h["Value"] = self.param_json(ctx, name, r, decrypt)?["Value"].take();
            h["Labels"] = json!(r.labels);
            if let Some(o) = h.as_object_mut() {
                o.remove("ARN");
            }
            out.push(h);
        }
        Ok(paged(out, start, n, "Parameters"))
    }

    fn label(&self, ctx: &RequestContext, b: &Value, add: bool) -> Result<Value, CloudError> {
        let name = s(b, "Name").unwrap_or_default();
        let item = self.item(ctx, name).ok_or_else(not_found)?;
        let version = match b["ParameterVersion"].as_u64() {
            Some(v) => v,
            None if add => item.current().map_or(0, |r| r.version),
            None => return Err(validation("ParameterVersion is required.")),
        };
        let rev = item
            .find(Selector::Version(version))
            .ok_or_else(|| version_not_found(name, &version.to_string()))?;
        let labels = strings(&b["Labels"]);
        if labels.is_empty() || labels.len() > 10 {
            return Err(validation("Labels must contain between 1 and 10 items."));
        }
        let key = Self::key(ctx, name);
        if add {
            let (good, bad): (Vec<_>, Vec<_>) = labels.into_iter().partition(|l| label_ok(l));
            let total = rev
                .labels
                .iter()
                .chain(&good)
                .collect::<std::collections::BTreeSet<_>>()
                .len();
            if total > 10 {
                return Err(err(
                    ErrorKind::InvalidArgument,
                    "ParameterVersionLabelLimitExceeded",
                    "A parameter version can have maximum 10 labels.",
                ));
            }
            self.params
                .label(&ctx.sandbox, &key, version, &good)
                .map_err(engine_error)?;
            Ok(json!({"InvalidLabels": bad, "ParameterVersion": version}))
        } else {
            let removed = self
                .params
                .unlabel(&ctx.sandbox, &key, version, &labels)
                .map_err(engine_error)?;
            let invalid: Vec<_> = labels
                .into_iter()
                .filter(|l| !removed.contains(l))
                .collect();
            Ok(json!({"RemovedLabels": removed, "InvalidLabels": invalid}))
        }
    }

    fn tags(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Option<Value>, CloudError> {
        if s(b, "ResourceType") != Some("Parameter") {
            return self.resource_tags(ctx, op, b).map(Some);
        }
        let name = s(b, "ResourceId").unwrap_or_default();
        self.item(ctx, name).ok_or_else(|| {
            err(ErrorKind::InvalidArgument, "InvalidResourceId", "The resource ID is not valid. Verify that you entered the correct ID and try again.")
        })?;
        let key = Self::key(ctx, name);
        match op {
            "ListTagsForResource" => {
                let r = self
                    .params
                    .get(&ctx.sandbox, &key)
                    .and_then(|i| i.current().cloned());
                let list: Vec<Value> = r
                    .map(|r| r.tags)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(k, v)| json!({"Key": k, "Value": v}))
                    .collect();
                Ok(Some(json!({"TagList": list})))
            }
            "AddTagsToResource" => {
                let add = tags_of(&b["Tags"]);
                self.params
                    .set_meta(&ctx.sandbox, &key, |r| r.tags.extend(add))
                    .map_err(engine_error)?;
                Ok(Some(json!({})))
            }
            _ => {
                let keys = strings(&b["TagKeys"]);
                self.params
                    .set_meta(&ctx.sandbox, &key, |r| {
                        r.tags.retain(|k, _| !keys.contains(k))
                    })
                    .map_err(engine_error)?;
                Ok(Some(json!({})))
            }
        }
    }

    pub(crate) fn parameter_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Option<Value>, CloudError> {
        let b = &input.body;
        let decrypt = b["WithDecryption"].as_bool().unwrap_or(false);
        let out = match op {
            "PutParameter" => self.put_parameter(ctx, b)?,
            "GetParameter" => {
                json!({"Parameter": self.get_one(ctx, s(b, "Name").unwrap_or_default(), decrypt)?})
            }
            "GetParameters" => {
                let names = strings(&b["Names"]);
                if names.is_empty() || names.len() > 10 {
                    return Err(validation("Names must contain between 1 and 10 items."));
                }
                let (mut found, mut invalid) = (Vec::new(), Vec::new());
                for n in names {
                    match self.get_one(ctx, &n, decrypt) {
                        Ok(p) => found.push(p),
                        Err(e)
                            if e.code == "ParameterNotFound"
                                || e.code == "ParameterVersionNotFound" =>
                        {
                            invalid.push(n)
                        }
                        Err(e) => return Err(e),
                    }
                }
                json!({"Parameters": found, "InvalidParameters": invalid})
            }
            "GetParametersByPath" => self.by_path(ctx, b, input)?,
            "DescribeParameters" => self.describe(ctx, b, input)?,
            "GetParameterHistory" => self.history(ctx, b, input)?,
            "DeleteParameter" => {
                let name = s(b, "Name").unwrap_or_default();
                self.item(ctx, name).ok_or_else(not_found)?;
                self.params.purge(&ctx.sandbox, &Self::key(ctx, name));
                json!({})
            }
            "DeleteParameters" => {
                let names = strings(&b["Names"]);
                if names.is_empty() || names.len() > 10 {
                    return Err(validation("Names must contain between 1 and 10 items."));
                }
                let (mut deleted, mut invalid) = (Vec::new(), Vec::new());
                for n in names {
                    if self.item(ctx, &n).is_some() {
                        self.params.purge(&ctx.sandbox, &Self::key(ctx, &n));
                        deleted.push(n);
                    } else {
                        invalid.push(n);
                    }
                }
                json!({"DeletedParameters": deleted, "InvalidParameters": invalid})
            }
            "LabelParameterVersion" => self.label(ctx, b, true)?,
            "UnlabelParameterVersion" => self.label(ctx, b, false)?,
            "ListTagsForResource" | "AddTagsToResource" | "RemoveTagsFromResource" => {
                return self.tags(ctx, op, b)
            }
            _ => return Ok(None),
        };
        Ok(Some(out))
    }
}

/// The public parameters that name the Amazon Linux images.
fn public_images(ctx: &RequestContext) -> Vec<Value> {
    let region = match &ctx.scope {
        Scope::Aws { region, .. } => region.as_str(),
        _ => "us-east-1",
    };
    amis::parameters(region)
        .into_iter()
        .map(|(name, id)| {
            let name = format!("{}{name}", amis::SSM_PATH);
            json!({
                "Name": name, "Type": "String", "Value": id, "Version": 1, "DataType": "text",
                "ARN": format!("arn:aws:ssm:{region}::parameter{name}"), "LastModifiedDate": 1_781_049_600,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_labels() {
        assert!(check_name("/app/db/url").is_ok());
        assert!(check_name("plain").is_ok());
        assert!(check_name("/aws/x").is_err());
        assert!(check_name("SSM-thing").is_err());
        assert!(check_name("a/b").is_err());
        assert!(check_name(&"/a".repeat(16)).is_err());
        assert!(label_ok("prod-1"));
        assert!(!label_ok("1prod"));
        assert!(!label_ok("aws-x"));
        assert_eq!(split_selector("/a/b:3"), ("/a/b", Some("3")));
        assert_eq!(split_selector("/a/b"), ("/a/b", None));
    }
}
