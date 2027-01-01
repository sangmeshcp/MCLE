//! Documents and Run Command. No managed instance exists in MCLE (nothing runs an SSM agent), so
//! a command can only name targets by tag or group, matches none and completes at once.

use crate::store::{
    error, filters, invalid, list, page, pick, required, strings, tag_filter, text,
};
use crate::Ssm;
use mcle_sdk::{CloudError, CrudRecord, OpInput, RequestContext};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

const DOCUMENT: &str = "document";
const COMMAND: &str = "command";
const MAX_CONTENT: usize = 65_536;
const TYPES: [&str; 8] = [
    "Command",
    "Policy",
    "Automation",
    "Session",
    "Package",
    "ApplicationConfiguration",
    "ApplicationConfigurationSchema",
    "ChangeCalendar",
];

/// The AWS documents Run Command is usually called with.
fn builtin(name: &str) -> Option<Value> {
    let (description, platforms) = match name {
        "AWS-RunShellScript" => (
            "Run a shell script or specify the commands to run.",
            json!(["Linux", "MacOS"]),
        ),
        "AWS-RunPowerShellScript" => (
            "Run a PowerShell script or specify the commands to run.",
            json!(["Windows", "Linux"]),
        ),
        _ => return None,
    };
    let content = json!({
        "schemaVersion": "1.2",
        "description": description,
        "parameters": {
            "commands": {"type": "StringList", "description": "The commands to run."},
            "workingDirectory": {"type": "String", "default": "", "description": "The working directory."},
            "executionTimeout": {"type": "String", "default": "3600", "description": "Seconds before the command times out."},
        },
    });
    Some(json!({
        "Name": name, "DocumentType": "Command", "DefaultVersion": "1", "LatestVersion": "1",
        "PlatformTypes": platforms, "_owner": "Amazon",
        "_versions": [{"DocumentVersion": "1", "Content": content.to_string(), "CreatedDate": 1_500_000_000.0}],
    }))
}

fn unknown(name: &str) -> CloudError {
    error(
        "InvalidDocument",
        format!("Document {name} does not exist."),
    )
}

/// The content as JSON, checked against the schema versions of the document type.
fn parse(content: &str, kind: &str) -> Result<Value, CloudError> {
    if content.len() > MAX_CONTENT {
        return Err(error(
            "MaxDocumentSizeExceeded",
            "The document is larger than 64 KB.",
        ));
    }
    let v: Value = serde_json::from_str(content).map_err(|e| {
        error(
            "InvalidDocumentContent",
            format!("MCLE reads JSON documents only: {e}"),
        )
    })?;
    if !v.is_object() {
        return Err(error(
            "InvalidDocumentContent",
            "The content is not an object.",
        ));
    }
    let schemas: &[&str] = match kind {
        "Command" => &["1.2", "2.0", "2.2"],
        "Automation" => &["0.3"],
        "Session" => &["1.0"],
        _ => return Ok(v),
    };
    if !schemas.contains(&text(&v, "schemaVersion")) {
        return Err(error(
            "InvalidDocumentSchemaVersion",
            format!(
                "A {kind} document takes schemaVersion {}.",
                schemas.join(", ")
            ),
        ));
    }
    Ok(v)
}

fn parameters(content: &Value) -> Vec<Value> {
    content["parameters"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, p)| {
            let mut out = json!({"Name": name, "Type": p["type"]});
            if let Some(d) = p["description"].as_str() {
                out["Description"] = json!(d);
            }
            match &p["default"] {
                Value::Null => {}
                Value::String(s) => out["DefaultValue"] = json!(s),
                other => out["DefaultValue"] = json!(other.to_string()),
            }
            out
        })
        .collect()
}

fn platforms(doc: &Value) -> Value {
    match &doc["PlatformTypes"] {
        Value::Null => json!(["Windows", "Linux", "MacOS"]),
        p => p.clone(),
    }
}

/// The version a request names, the default one when it names none.
fn version<'a>(doc: &'a Value, b: &Value) -> Result<&'a Value, CloudError> {
    let wanted = match b["DocumentVersion"].as_str() {
        Some("$LATEST") => Some(text(doc, "LatestVersion")),
        Some("$DEFAULT") => Some(text(doc, "DefaultVersion")),
        other => other,
    };
    let named = b["VersionName"].as_str();
    let wanted = wanted.or_else(|| named.is_none().then(|| text(doc, "DefaultVersion")));
    doc["_versions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|v| {
            wanted.is_none_or(|w| v["DocumentVersion"] == w)
                && named.is_none_or(|n| v["VersionName"] == n)
        })
        .ok_or_else(|| {
            error(
                "InvalidDocumentVersion",
                "The document version does not exist.",
            )
        })
}

impl Ssm {
    fn document(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        builtin(name)
            .or_else(|| self.record(ctx, DOCUMENT, name).map(|r| r.body))
            .ok_or_else(|| unknown(name))
    }

    fn own_document(&self, ctx: &RequestContext, name: &str) -> Result<CrudRecord, CloudError> {
        if builtin(name).is_some() {
            return Err(error(
                "InvalidDocumentOperation",
                "An AWS document cannot be changed.",
            ));
        }
        self.record(ctx, DOCUMENT, name)
            .ok_or_else(|| unknown(name))
    }

    fn description(ctx: &RequestContext, doc: &Value, v: &Value) -> Value {
        let content: Value = serde_json::from_str(text(v, "Content")).unwrap_or_default();
        let mut out = json!({
            "Name": doc["Name"], "Status": "Active", "HashType": "Sha256",
            "Hash": format!("{:x}", Sha256::digest(text(v, "Content").as_bytes())),
            "Owner": doc.get("_owner").cloned().unwrap_or_else(|| json!(Self::account(ctx))),
            "CreatedDate": v["CreatedDate"], "DocumentVersion": v["DocumentVersion"],
            "DocumentFormat": "JSON", "DocumentType": doc["DocumentType"],
            "DefaultVersion": doc["DefaultVersion"], "LatestVersion": doc["LatestVersion"],
            "Parameters": parameters(&content), "PlatformTypes": platforms(doc),
            "Tags": list(&doc["_tags"]),
        });
        for (k, from) in [
            ("SchemaVersion", &content["schemaVersion"]),
            ("Description", &content["description"]),
            ("VersionName", &v["VersionName"]),
            ("DisplayName", &v["DisplayName"]),
            ("TargetType", &doc["TargetType"]),
            ("Requires", &doc["Requires"]),
        ] {
            if !from.is_null() {
                out[k] = from.clone();
            }
        }
        out
    }

    fn create_document(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let name = required(b, "Name")?;
        let reserved = ["aws", "amazon", "amzn"]
            .iter()
            .any(|p| name.to_ascii_lowercase().starts_with(p));
        let ok = |c: char| c.is_ascii_alphanumeric() || "_-.:".contains(c);
        if !(3..=128).contains(&name.len()) || !name.chars().all(ok) || reserved {
            return Err(invalid(format!("{name:?} is not a valid document name.")));
        }
        if b["Attachments"].as_array().is_some_and(|a| !a.is_empty()) {
            return Err(invalid("MCLE keeps no document attachments."));
        }
        if b["DocumentFormat"].as_str().is_some_and(|f| f != "JSON") {
            return Err(invalid("MCLE reads JSON documents only."));
        }
        let kind = b["DocumentType"].as_str().unwrap_or("Command");
        if !TYPES.contains(&kind) {
            return Err(invalid(format!("MCLE does not keep {kind} documents.")));
        }
        let content = required(b, "Content")?;
        parse(content, kind)?;
        if self.record(ctx, DOCUMENT, name).is_some() {
            return Err(error(
                "DocumentAlreadyExists",
                "The specified document already exists.",
            ));
        }
        let mut first = pick(b, &["VersionName", "DisplayName"]);
        first["DocumentVersion"] = json!("1");
        first["Content"] = json!(content);
        first["CreatedDate"] = self.now();
        let mut doc = pick(b, &["TargetType", "Requires"]);
        doc["Name"] = json!(name);
        doc["DocumentType"] = json!(kind);
        doc["DefaultVersion"] = json!("1");
        doc["LatestVersion"] = json!("1");
        doc["_versions"] = json!([first]);
        doc["_tags"] = json!(list(&b["Tags"]));
        let out = Self::description(ctx, &doc, &first);
        self.insert(ctx, DOCUMENT, name, doc)?;
        Ok(json!({ "DocumentDescription": out }))
    }

    fn update_document(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let rec = self.own_document(ctx, required(b, "Name")?)?;
        if b["Attachments"].as_array().is_some_and(|a| !a.is_empty()) {
            return Err(invalid("MCLE keeps no document attachments."));
        }
        if b["DocumentFormat"].as_str().is_some_and(|f| f != "JSON") {
            return Err(invalid("MCLE reads JSON documents only."));
        }
        let mut doc = rec.body.clone();
        let content = required(b, "Content")?;
        parse(content, text(&doc, "DocumentType"))?;
        let base = version(
            &doc,
            &json!({"DocumentVersion": b["DocumentVersion"].as_str().unwrap_or("$LATEST")}),
        )?;
        if base["Content"] == content {
            return Err(error(
                "DuplicateDocumentContent",
                "The content matches the version being updated.",
            ));
        }
        let mut versions = list(&doc["_versions"]);
        if versions.len() >= 1000 {
            return Err(error(
                "DocumentVersionLimitExceeded",
                "The document has too many versions.",
            ));
        }
        if let Some(name) = b["VersionName"].as_str() {
            if versions.iter().any(|v| v["VersionName"] == name) {
                return Err(error(
                    "DuplicateDocumentVersionName",
                    "The version name is already used.",
                ));
            }
        }
        let next = text(&doc, "LatestVersion").parse::<u64>().unwrap_or(0) + 1;
        let mut added = pick(b, &["VersionName", "DisplayName"]);
        added["DocumentVersion"] = json!(next.to_string());
        added["Content"] = json!(content);
        added["CreatedDate"] = self.now();
        versions.push(added.clone());
        doc["_versions"] = json!(versions);
        doc["LatestVersion"] = json!(next.to_string());
        if let Some(t) = b["TargetType"].as_str() {
            doc["TargetType"] = json!(t);
        }
        let out = Self::description(ctx, &doc, &added);
        self.store(ctx, rec, doc)?;
        Ok(json!({ "DocumentDescription": out }))
    }

    fn delete_document(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let rec = self.own_document(ctx, required(b, "Name")?)?;
        if !list(&rec.body["_shared"]).is_empty() {
            return Err(error(
                "InvalidDocumentOperation",
                "The document is shared. Remove the permissions before deleting it.",
            ));
        }
        let mut doc = rec.body.clone();
        if !b["DocumentVersion"].is_null() || !b["VersionName"].is_null() {
            let gone = version(&doc, b)?["DocumentVersion"].clone();
            let mut versions = list(&doc["_versions"]);
            if versions.len() > 1 {
                if gone == doc["DefaultVersion"] {
                    return Err(error(
                        "InvalidDocumentOperation",
                        "The default version cannot be deleted.",
                    ));
                }
                versions.retain(|v| v["DocumentVersion"] != gone);
                if let Some(last) = versions.last() {
                    doc["LatestVersion"] = last["DocumentVersion"].clone();
                }
                doc["_versions"] = json!(versions);
                self.store(ctx, rec, doc)?;
                return Ok(json!({}));
            }
        }
        self.drop_record(ctx, DOCUMENT, &rec);
        Ok(json!({}))
    }

    fn list_documents(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let b = &input.body;
        let mut wanted: Vec<(String, Vec<String>)> = list(&b["DocumentFilterList"])
            .iter()
            .map(|f| {
                (
                    text(f, "key").to_string(),
                    vec![text(f, "value").to_string()],
                )
            })
            .collect();
        if !wanted.is_empty() && !list(&b["Filters"]).is_empty() {
            return Err(invalid("Give DocumentFilterList or Filters, not both."));
        }
        for f in list(&b["Filters"]) {
            wanted.push((text(&f, "Key").to_string(), strings(&f["Values"])));
        }
        let mut docs: Vec<Value> = ["AWS-RunPowerShellScript", "AWS-RunShellScript"]
            .iter()
            .filter_map(|n| builtin(n))
            .chain(self.records(ctx, DOCUMENT).into_iter().map(|r| r.body))
            .collect();
        docs.sort_by(|a, b| text(a, "Name").cmp(text(b, "Name")));
        let account = Self::account(ctx);
        let mut out = Vec::new();
        'docs: for doc in docs {
            for (key, values) in &wanted {
                let any = |x: &str| values.iter().any(|v| v == x);
                let keep = match key.as_str() {
                    "Name" => values
                        .iter()
                        .any(|v| text(&doc, "Name").starts_with(v.as_str())),
                    "Owner" => {
                        let amazon = doc["_owner"] == "Amazon";
                        values.iter().any(|v| match v.as_str() {
                            "All" => true,
                            "Self" => !amazon,
                            "Amazon" => amazon,
                            "Public" => list(&doc["_shared"]).iter().any(|a| a == "all"),
                            "Private" => {
                                !amazon && list(&doc["_shared"]).iter().all(|a| a != "all")
                            }
                            "ThirdParty" => false,
                            other => other == account && !amazon,
                        })
                    }
                    "DocumentType" => any(text(&doc, "DocumentType")),
                    "TargetType" => any(text(&doc, "TargetType")),
                    "PlatformTypes" => strings(&platforms(&doc)).iter().any(|p| any(p)),
                    k if k == "tag-key" || k.starts_with("tag:") => {
                        tag_filter(&doc["_tags"], k, values)
                    }
                    other => {
                        return Err(error(
                            "InvalidFilterKey",
                            format!("The filter key {other:?} is not valid."),
                        ))
                    }
                };
                if !keep {
                    continue 'docs;
                }
            }
            let v = version(&doc, &json!({}))?;
            let full = Self::description(ctx, &doc, v);
            out.push(pick(
                &full,
                &[
                    "Name",
                    "CreatedDate",
                    "DisplayName",
                    "Owner",
                    "VersionName",
                    "PlatformTypes",
                    "DocumentVersion",
                    "DocumentType",
                    "SchemaVersion",
                    "DocumentFormat",
                    "TargetType",
                    "Tags",
                    "Requires",
                ],
            ));
        }
        page(input, "DocumentIdentifiers", out, (1, 50))
    }

    fn document_permission(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let b = &input.body;
        if text(b, "PermissionType") != "Share" {
            return Err(error(
                "InvalidPermissionType",
                "The permission type is Share.",
            ));
        }
        let rec = self.own_document(ctx, required(b, "Name")?)?;
        let mut shared = strings(&rec.body["_shared"]);
        if op == "DescribeDocumentPermission" {
            let shared_version = rec.body["_sharedVersion"].as_str().unwrap_or("$DEFAULT");
            let infos: Vec<Value> = shared
                .iter()
                .map(|a| json!({"AccountId": a, "SharedDocumentVersion": shared_version}))
                .collect();
            let mut out = page(input, "AccountSharingInfoList", infos, (1, 200))?;
            out["AccountIds"] = json!(list(&out["AccountSharingInfoList"])
                .iter()
                .map(|i| i["AccountId"].clone())
                .collect::<Vec<_>>());
            return Ok(out);
        }
        let add = strings(&b["AccountIdsToAdd"]);
        let remove = strings(&b["AccountIdsToRemove"]);
        if add.len() > 20 || remove.len() > 20 {
            return Err(error(
                "DocumentPermissionLimit",
                "At most 20 accounts at a time.",
            ));
        }
        let account =
            |a: &str| a == "all" || a.len() == 12 && a.bytes().all(|c| c.is_ascii_digit());
        let lower = |a: &String| a.to_ascii_lowercase();
        if !add.iter().chain(&remove).all(|a| account(&lower(a))) {
            return Err(invalid("An account id is 12 digits, or All."));
        }
        shared.retain(|a| !remove.iter().any(|r| lower(r) == *a));
        for a in add.iter().map(lower) {
            if !shared.contains(&a) {
                shared.push(a);
            }
        }
        let mut doc = rec.body.clone();
        doc["_shared"] = json!(shared);
        if let Some(v) = b["SharedDocumentVersion"].as_str() {
            doc["_sharedVersion"] = json!(v);
        }
        self.store(ctx, rec, doc)?;
        Ok(json!({}))
    }

    /// The values of each declared parameter, checked against the document.
    fn arguments(content: &Value, given: &Value) -> Result<(), CloudError> {
        let refused = |m: String| error("InvalidParameters", m);
        let declared = content["parameters"]
            .as_object()
            .cloned()
            .unwrap_or_else(Map::new);
        for (name, values) in given.as_object().into_iter().flatten() {
            let Some(p) = declared.get(name) else {
                return Err(refused(format!("The document has no parameter {name}.")));
            };
            if p["type"] != "StringList" && list(values).len() != 1 {
                return Err(refused(format!("The parameter {name} takes one value.")));
            }
            let allowed = list(&p["allowedValues"]);
            if !allowed.is_empty() && !list(values).iter().all(|v| allowed.contains(v)) {
                return Err(refused(format!("A value of {name} is not allowed.")));
            }
        }
        for (name, p) in &declared {
            if p.get("default").is_none() && given.get(name).is_none() {
                return Err(refused(format!("The parameter {name} is required.")));
            }
        }
        Ok(())
    }

    fn send_command(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let name = required(b, "DocumentName")?;
        // The ARN of a document of this account names it too.
        let name = name.rsplit_once(":document/").map_or(name, |(_, n)| n);
        let doc = self.document(ctx, name)?;
        if doc["DocumentType"] != "Command" {
            return Err(error(
                "InvalidDocument",
                "Run Command takes a Command document.",
            ));
        }
        let v = version(&doc, b)?;
        let content: Value = serde_json::from_str(text(v, "Content")).unwrap_or_default();
        if let Some(hash) = b["DocumentHash"].as_str() {
            if b["DocumentHashType"] == "Sha1"
                || hash != format!("{:x}", Sha256::digest(text(v, "Content").as_bytes()))
            {
                return Err(error(
                    "InvalidDocument",
                    "The document hash does not match.",
                ));
            }
        }
        Self::arguments(&content, &b["Parameters"])?;
        let ids = strings(&b["InstanceIds"]);
        let targets = list(&b["Targets"]);
        if ids.is_empty() && targets.is_empty() {
            return Err(invalid("Give InstanceIds or Targets."));
        }
        if !ids.is_empty() || targets.iter().any(|t| t["Key"] == "InstanceIds") {
            return Err(error(
                "InvalidInstanceId",
                "Instances not in a valid state for account: MCLE instances run no SSM agent.",
            ));
        }
        let timeout = b["TimeoutSeconds"].as_u64().unwrap_or(3600);
        if !(30..=2_592_000).contains(&timeout) {
            return Err(invalid("TimeoutSeconds must be between 30 and 2592000."));
        }
        let id = self.host.ids.uuid().to_string();
        let now = self.host.clock.now();
        let expires = (now + time::Duration::seconds(timeout as i64)).unix_timestamp();
        let mut command = pick(
            b,
            &[
                "Comment",
                "DocumentHash",
                "TimeoutSeconds",
                "OutputS3Region",
                "OutputS3BucketName",
                "OutputS3KeyPrefix",
                "NotificationConfig",
                "CloudWatchOutputConfig",
                "AlarmConfiguration",
            ],
        );
        if let Some(role) = b["ServiceRoleArn"].as_str() {
            command["ServiceRole"] = json!(role);
        }
        for (k, value) in [
            ("CommandId", json!(id)),
            ("DocumentName", json!(name)),
            ("DocumentVersion", v["DocumentVersion"].clone()),
            (
                "Parameters",
                b.get("Parameters").cloned().unwrap_or_else(|| json!({})),
            ),
            ("InstanceIds", json!([])),
            ("Targets", json!(targets)),
            ("RequestedDateTime", self.now()),
            ("ExpiresAfter", json!(expires)),
            ("Status", json!("Success")),
            ("StatusDetails", json!("NoInstancesInTag")),
            (
                "MaxConcurrency",
                json!(b["MaxConcurrency"].as_str().unwrap_or("50")),
            ),
            ("MaxErrors", json!(b["MaxErrors"].as_str().unwrap_or("0"))),
            ("TargetCount", json!(0)),
            ("CompletedCount", json!(0)),
            ("ErrorCount", json!(0)),
            ("DeliveryTimedOutCount", json!(0)),
        ] {
            command[k] = value;
        }
        self.insert(ctx, COMMAND, &id, command.clone())?;
        Ok(json!({ "Command": command }))
    }

    fn command(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        self.record(ctx, COMMAND, id)
            .map(|r| r.body)
            .ok_or_else(|| error("InvalidCommandId", "The command does not exist."))
    }

    fn list_commands(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let b = &input.body;
        let mut out: Vec<Value> = self
            .records(ctx, COMMAND)
            .into_iter()
            .map(|r| r.body)
            .collect();
        if let Some(id) = b["CommandId"].as_str() {
            self.command(ctx, id)?;
            out.retain(|c| c["CommandId"] == id);
        }
        // No command reaches an instance.
        if !b["InstanceId"].is_null() {
            out.clear();
        }
        for f in list(&b["Filters"]) {
            let (key, value) = (text(&f, "key"), text(&f, "value"));
            let bound = || {
                OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
                    .map(|t| t.unix_timestamp() as f64)
                    .map_err(|_| invalid(format!("{value:?} is not a timestamp.")))
            };
            match key {
                "DocumentName" => out.retain(|c| c["DocumentName"] == value),
                "Status" => out.retain(|c| c["Status"] == value),
                "ExecutionStage" => out.retain(|_| value == "Complete"),
                "InvokedAfter" => {
                    let t = bound()?;
                    out.retain(|c| c["RequestedDateTime"].as_f64().is_some_and(|x| x >= t));
                }
                "InvokedBefore" => {
                    let t = bound()?;
                    out.retain(|c| c["RequestedDateTime"].as_f64().is_some_and(|x| x <= t));
                }
                other => {
                    return Err(error(
                        "InvalidFilterKey",
                        format!("The filter key {other:?} is not valid."),
                    ))
                }
            }
        }
        out.sort_by(|a, b| {
            let at = |c: &Value| c["RequestedDateTime"].as_f64().unwrap_or(0.0);
            at(b).total_cmp(&at(a))
        });
        page(input, "Commands", out, (1, 50))
    }

    pub(crate) fn document_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Option<Value>, CloudError> {
        let b = &input.body;
        let out = match op {
            "CreateDocument" => self.create_document(ctx, b)?,
            "UpdateDocument" => self.update_document(ctx, b)?,
            "DeleteDocument" => self.delete_document(ctx, b)?,
            "GetDocument" => {
                if b["DocumentFormat"].as_str().is_some_and(|f| f != "JSON") {
                    return Err(invalid("MCLE returns JSON documents only."));
                }
                let doc = self.document(ctx, required(b, "Name")?)?;
                let v = version(&doc, b)?;
                let mut out = pick(
                    v,
                    &[
                        "CreatedDate",
                        "DocumentVersion",
                        "Content",
                        "VersionName",
                        "DisplayName",
                    ],
                );
                out["Name"] = doc["Name"].clone();
                out["DocumentType"] = doc["DocumentType"].clone();
                out["DocumentFormat"] = json!("JSON");
                out["Status"] = json!("Active");
                if !doc["Requires"].is_null() {
                    out["Requires"] = doc["Requires"].clone();
                }
                out
            }
            "DescribeDocument" => {
                let doc = self.document(ctx, required(b, "Name")?)?;
                let v = version(&doc, b)?;
                json!({ "Document": Self::description(ctx, &doc, v) })
            }
            "ListDocuments" => self.list_documents(ctx, input)?,
            "UpdateDocumentDefaultVersion" => {
                let rec = self.own_document(ctx, required(b, "Name")?)?;
                let mut doc = rec.body.clone();
                let v = version(&doc, &pick(b, &["DocumentVersion"]))?.clone();
                doc["DefaultVersion"] = v["DocumentVersion"].clone();
                let mut out = json!({"Name": doc["Name"], "DefaultVersion": v["DocumentVersion"]});
                if !v["VersionName"].is_null() {
                    out["DefaultVersionName"] = v["VersionName"].clone();
                }
                self.store(ctx, rec, doc)?;
                json!({ "Description": out })
            }
            "DescribeDocumentPermission" | "ModifyDocumentPermission" => {
                self.document_permission(ctx, op, input)?
            }
            "SendCommand" => self.send_command(ctx, b)?,
            "ListCommands" => self.list_commands(ctx, input)?,
            "CancelCommand" => {
                // Every command has completed already, so there is nothing to stop.
                self.command(ctx, required(b, "CommandId")?)?;
                if !list(&b["InstanceIds"]).is_empty() {
                    return Err(error(
                        "InvalidInstanceId",
                        "The command ran on no instance.",
                    ));
                }
                json!({})
            }
            "ListCommandInvocations" => {
                if let Some(id) = b["CommandId"].as_str() {
                    self.command(ctx, id)?;
                }
                filters(&b["Filters"], &[])?;
                page(input, "CommandInvocations", Vec::new(), (1, 50))?
            }
            "GetCommandInvocation" => {
                self.command(ctx, required(b, "CommandId")?)?;
                return Err(error(
                    "InvocationDoesNotExist",
                    "The command was not invoked on this instance.",
                ));
            }
            "DescribeInstanceInformation" => {
                page(input, "InstanceInformationList", Vec::new(), (5, 50))?
            }
            _ => return Ok(None),
        };
        Ok(Some(out))
    }
}
