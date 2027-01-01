//! Patch baselines and patch groups. Nothing is patched; the predefined baselines approve no
//! real patches.

use crate::store::{error, invalid, list, page, pick, required, strings, text};
use crate::Ssm;
use mcle_sdk::{CloudError, CrudRecord, OpInput, RequestContext};
use serde_json::{json, Value};

const BASELINE: &str = "patch_baseline";
const GROUP: &str = "patch_group";

const SYSTEMS: [&str; 15] = [
    "WINDOWS",
    "AMAZON_LINUX",
    "AMAZON_LINUX_2",
    "AMAZON_LINUX_2022",
    "AMAZON_LINUX_2023",
    "UBUNTU",
    "REDHAT_ENTERPRISE_LINUX",
    "SUSE",
    "CENTOS",
    "ORACLE_LINUX",
    "DEBIAN",
    "MACOS",
    "RASPBIAN",
    "ROCKY_LINUX",
    "ALMA_LINUX",
];

const FIELDS: [&str; 10] = [
    "Name",
    "GlobalFilters",
    "ApprovalRules",
    "ApprovedPatches",
    "ApprovedPatchesComplianceLevel",
    "ApprovedPatchesEnableNonSecurity",
    "RejectedPatches",
    "RejectedPatchesAction",
    "Description",
    "Sources",
];

/// The predefined baseline of an operating system.
fn predefined(system: &str) -> Value {
    let n = SYSTEMS.iter().position(|s| *s == system).unwrap_or(0);
    let short: String = system
        .split('_')
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_string() + &c.as_str().to_ascii_lowercase())
                .unwrap_or_default()
        })
        .collect();
    let name = match system {
        "WINDOWS" => "AWS-DefaultPatchBaseline".to_string(),
        _ => format!("AWS-{short}DefaultPatchBaseline"),
    };
    json!({
        "BaselineId": format!("pb-0000000000000{:04x}", n + 1), "Name": name,
        "OperatingSystem": system, "Description": format!("Default Patch Baseline for {short}"),
        "ApprovedPatches": [], "RejectedPatches": [], "GlobalFilters": {"PatchFilters": []},
        "ApprovalRules": {"PatchRules": []}, "ApprovedPatchesComplianceLevel": "UNSPECIFIED",
        "CreatedDate": 1_500_000_000.0, "ModifiedDate": 1_500_000_000.0, "_owner": "AWS",
    })
}

fn predefined_by_id(id: &str) -> Option<Value> {
    SYSTEMS
        .iter()
        .map(|s| predefined(s))
        .find(|b| b["BaselineId"] == id)
}

fn missing(id: &str) -> CloudError {
    error(
        "DoesNotExistException",
        format!("Patch baseline {id} does not exist."),
    )
}

/// The key of a patch group's registration for one operating system.
fn group_id(group: &str, system: &str) -> String {
    format!("{system}:{group}")
}

impl Ssm {
    fn own_baseline(&self, ctx: &RequestContext, id: &str) -> Result<CrudRecord, CloudError> {
        self.record(ctx, BASELINE, id).ok_or_else(|| missing(id))
    }

    fn baseline(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        predefined_by_id(id)
            .or_else(|| self.record(ctx, BASELINE, id).map(|r| r.body))
            .ok_or_else(|| missing(id))
    }

    fn baseline_view(&self, ctx: &RequestContext, body: &Value) -> Value {
        let mut out = pick(body, &FIELDS);
        for k in [
            "BaselineId",
            "OperatingSystem",
            "CreatedDate",
            "ModifiedDate",
        ] {
            out[k] = body[k].clone();
        }
        let groups: Vec<Value> = self
            .records(ctx, GROUP)
            .into_iter()
            .filter(|g| g.body["BaselineId"] == body["BaselineId"])
            .map(|g| g.body["PatchGroup"].clone())
            .collect();
        out["PatchGroups"] = json!(groups);
        if !body["AvailableSecurityUpdatesComplianceStatus"].is_null() {
            out["AvailableSecurityUpdatesComplianceStatus"] =
                body["AvailableSecurityUpdatesComplianceStatus"].clone();
        }
        out
    }

    pub(crate) fn patch_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Option<Value>, CloudError> {
        let b = &input.body;
        let out = match op {
            "CreatePatchBaseline" => {
                if let Some(id) = self.replayed(ctx, BASELINE, b)? {
                    return Ok(Some(json!({ "BaselineId": id })));
                }
                let name = required(b, "Name")?;
                if !(3..=128).contains(&name.len()) || name.to_ascii_uppercase().starts_with("AWS-")
                {
                    return Err(invalid(format!("{name:?} is not a valid baseline name.")));
                }
                let system = b["OperatingSystem"].as_str().unwrap_or("WINDOWS");
                if !SYSTEMS.contains(&system) {
                    return Err(invalid(format!("MCLE knows no operating system {system}.")));
                }
                let mut body = pick(b, &FIELDS);
                for (k, default) in [
                    ("ApprovedPatches", json!([])),
                    ("RejectedPatches", json!([])),
                    ("GlobalFilters", json!({"PatchFilters": []})),
                    ("ApprovalRules", json!({"PatchRules": []})),
                    ("ApprovedPatchesComplianceLevel", json!("UNSPECIFIED")),
                    ("RejectedPatchesAction", json!("ALLOW_AS_DEPENDENCY")),
                    ("ApprovedPatchesEnableNonSecurity", json!(false)),
                ] {
                    if body[k].is_null() {
                        body[k] = default;
                    }
                }
                let id = format!("pb-{}", self.hex(17));
                body["BaselineId"] = json!(id);
                body["OperatingSystem"] = json!(system);
                if let Some(s) = b["AvailableSecurityUpdatesComplianceStatus"].as_str() {
                    body["AvailableSecurityUpdatesComplianceStatus"] = json!(s);
                }
                body["CreatedDate"] = self.now();
                body["ModifiedDate"] = self.now();
                body["_tags"] = json!(list(&b["Tags"]));
                body["_request"] = b.clone();
                self.insert(ctx, BASELINE, &id, body)?;
                json!({ "BaselineId": id })
            }
            "GetPatchBaseline" => {
                let body = self.baseline(ctx, required(b, "BaselineId")?)?;
                self.baseline_view(ctx, &body)
            }
            "UpdatePatchBaseline" => {
                let rec = self.own_baseline(ctx, required(b, "BaselineId")?)?;
                let replace = b["Replace"] == true;
                if replace && b["Name"].is_null() {
                    return Err(invalid("Name is required when Replace is true."));
                }
                let mut body = rec.body.clone();
                for k in FIELDS
                    .iter()
                    .copied()
                    .chain(["AvailableSecurityUpdatesComplianceStatus"])
                {
                    match b.get(k).filter(|v| !v.is_null()) {
                        Some(v) => body[k] = v.clone(),
                        None if replace => {
                            if let Some(o) = body.as_object_mut() {
                                o.remove(k);
                            }
                        }
                        None => {}
                    }
                }
                body["ModifiedDate"] = self.now();
                let mut out = self.baseline_view(ctx, &body);
                if let Some(o) = out.as_object_mut() {
                    o.remove("PatchGroups");
                }
                self.store(ctx, rec, body)?;
                out
            }
            "DeletePatchBaseline" => {
                let id = required(b, "BaselineId")?;
                if predefined_by_id(id).is_some() {
                    return Err(invalid("A predefined baseline cannot be deleted."));
                }
                if let Some(rec) = self.record(ctx, BASELINE, id) {
                    if self
                        .records(ctx, GROUP)
                        .iter()
                        .any(|g| g.body["BaselineId"] == id)
                    {
                        return Err(error(
                            "ResourceInUseException",
                            "Patch groups are registered with the baseline.",
                        ));
                    }
                    self.drop_record(ctx, BASELINE, &rec);
                }
                json!({ "BaselineId": id })
            }
            "DescribePatchBaselines" => {
                let mut found: Vec<Value> = SYSTEMS
                    .iter()
                    .map(|s| predefined(s))
                    .chain(self.records(ctx, BASELINE).into_iter().map(|r| r.body))
                    .collect();
                for f in list(&b["Filters"]) {
                    let values = strings(&f["Values"]);
                    let any = |x: &str| values.iter().any(|v| v == x);
                    match text(&f, "Key") {
                        "NAME_PREFIX" => found.retain(|p| {
                            values
                                .iter()
                                .any(|v| text(p, "Name").starts_with(v.as_str()))
                        }),
                        "OWNER" => found.retain(|p| {
                            any("All") || any(if p["_owner"] == "AWS" { "AWS" } else { "Self" })
                        }),
                        "OPERATING_SYSTEM" => found.retain(|p| any(text(p, "OperatingSystem"))),
                        other => {
                            return Err(invalid(format!("The filter key {other:?} is not valid.")))
                        }
                    }
                }
                let found = found
                    .iter()
                    .map(|p| {
                        let mut v = json!({
                            "BaselineId": p["BaselineId"], "BaselineName": p["Name"],
                            "OperatingSystem": p["OperatingSystem"],
                            "DefaultBaseline": p["_owner"] == "AWS",
                        });
                        if !p["Description"].is_null() {
                            v["BaselineDescription"] = p["Description"].clone();
                        }
                        v
                    })
                    .collect();
                page(input, "BaselineIdentities", found, (1, 100))?
            }
            "RegisterPatchBaselineForPatchGroup" => {
                let (id, group) = (required(b, "BaselineId")?, required(b, "PatchGroup")?);
                let system = self.baseline(ctx, id)?["OperatingSystem"].clone();
                let system = system.as_str().unwrap_or_default();
                let key = group_id(group, system);
                if self.record(ctx, GROUP, &key).is_some() {
                    return Err(error(
                        "AlreadyExistsException",
                        format!("The patch group {group} already has a baseline for {system}."),
                    ));
                }
                let out = json!({"BaselineId": id, "PatchGroup": group});
                self.insert(ctx, GROUP, &key, out.clone())?;
                out
            }
            "DeregisterPatchBaselineForPatchGroup" => {
                let (id, group) = (required(b, "BaselineId")?, required(b, "PatchGroup")?);
                let rec = self
                    .records(ctx, GROUP)
                    .into_iter()
                    .find(|g| g.body["BaselineId"] == id && g.body["PatchGroup"] == group)
                    .ok_or_else(|| {
                        error(
                            "InvalidResourceId",
                            "The patch group is not registered with the baseline.",
                        )
                    })?;
                self.drop_record(ctx, GROUP, &rec);
                json!({"BaselineId": id, "PatchGroup": group})
            }
            "GetPatchBaselineForPatchGroup" => {
                let group = required(b, "PatchGroup")?;
                let system = b["OperatingSystem"].as_str().unwrap_or("WINDOWS");
                if !SYSTEMS.contains(&system) {
                    return Err(invalid(format!("MCLE knows no operating system {system}.")));
                }
                let id = self
                    .record(ctx, GROUP, &group_id(group, system))
                    .map(|g| g.body["BaselineId"].clone())
                    .unwrap_or_else(|| predefined(system)["BaselineId"].clone());
                json!({"BaselineId": id, "PatchGroup": group, "OperatingSystem": system})
            }
            _ => return Ok(None),
        };
        Ok(Some(out))
    }
}
