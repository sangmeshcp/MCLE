use super::{filters, invalid, matches, strings, Ec2};
use mcle_sdk::{CloudError, CrudRecord, OpInput, OpOutput, RequestContext};
use serde_json::{json, Map, Value};

const TY: &str = "launch_template";

/// Query wire names of list members in `RequestLaunchTemplateData` that differ from the
/// member names used in responses.
const LISTS: [(&str, &str); 22] = [
    ("BlockDeviceMapping", "BlockDeviceMappings"),
    ("NetworkInterface", "NetworkInterfaces"),
    ("SecurityGroupId", "SecurityGroupIds"),
    ("SecurityGroup", "SecurityGroups"),
    ("TagSpecification", "TagSpecifications"),
    ("Tag", "Tags"),
    ("LicenseSpecification", "LicenseSpecifications"),
    ("ElasticGpuSpecification", "ElasticGpuSpecifications"),
    (
        "ElasticInferenceAccelerator",
        "ElasticInferenceAccelerators",
    ),
    ("SecondaryInterface", "SecondaryInterfaces"),
    ("Ipv4Prefix", "Ipv4Prefixes"),
    ("Ipv6Prefix", "Ipv6Prefixes"),
    ("Ipv6Address", "Ipv6Addresses"),
    ("PrivateIpAddress", "PrivateIpAddresses"),
    ("AcceleratorManufacturer", "AcceleratorManufacturers"),
    ("AcceleratorName", "AcceleratorNames"),
    ("AcceleratorType", "AcceleratorTypes"),
    ("AllowedInstanceType", "AllowedInstanceTypes"),
    ("CpuManufacturer", "CpuManufacturers"),
    ("ExcludedInstanceType", "ExcludedInstanceTypes"),
    ("InstanceGeneration", "InstanceGenerations"),
    ("LocalStorageType", "LocalStorageTypes"),
];

/// Request template data (query wire names) as response members.
fn response_data(v: &Value, in_interface: bool) -> Value {
    match v {
        Value::Object(o) => {
            let mut out = Map::new();
            for (k, v) in o {
                let name = match (k.as_str(), v.is_array()) {
                    ("SecurityGroupId", true) if in_interface => "Groups",
                    (k, true) => LISTS.iter().find(|(w, _)| *w == k).map_or(k, |(_, m)| *m),
                    (k, false) => k,
                };
                let nested = in_interface || name == "NetworkInterfaces";
                out.insert(name.to_string(), response_data(v, nested));
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| response_data(x, in_interface)).collect()),
        other => other.clone(),
    }
}

fn not_found_id(id: &str) -> CloudError {
    CloudError::not_found(format!(
        "The specified launch template, with template ID {id}, does not exist."
    ))
    .with_code("InvalidLaunchTemplateId.NotFound")
}

fn not_found_name(name: &str) -> CloudError {
    CloudError::not_found(format!(
        "The specified launch template, with template name {name}, does not exist."
    ))
    .with_code("InvalidLaunchTemplateName.NotFoundException")
}

fn summary(rec: &CrudRecord) -> Value {
    let mut b = rec.body.clone();
    if let Some(o) = b.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    b
}

fn versions(rec: &CrudRecord) -> Vec<Value> {
    rec.body["_versions"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

impl Ec2 {
    pub(crate) fn template_of(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<CrudRecord, CloudError> {
        if let Some(id) = b.get("LaunchTemplateId").and_then(Value::as_str) {
            return self.get(ctx, TY, id).ok_or_else(|| not_found_id(id));
        }
        let name = b["LaunchTemplateName"].as_str().unwrap_or_default();
        self.by_name(ctx, name).ok_or_else(|| not_found_name(name))
    }

    fn by_name(&self, ctx: &RequestContext, name: &str) -> Option<CrudRecord> {
        self.generic
            .engine()
            .list(&ctx.sandbox, TY, &Self::parent(ctx).1)
            .into_iter()
            .find(|r| r.body["LaunchTemplateName"] == name)
    }

    pub(crate) fn now_iso(&self) -> String {
        self.host
            .clock
            .now()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default()
    }

    fn version(
        &self,
        ctx: &RequestContext,
        rec: &Value,
        number: u64,
        b: &Value,
        base: Option<&Value>,
    ) -> Value {
        let mut data = base.cloned().unwrap_or_else(|| json!({}));
        if let (Some(d), Some(new)) = (
            data.as_object_mut(),
            response_data(&b["LaunchTemplateData"], false).as_object(),
        ) {
            for (k, v) in new {
                d.insert(k.clone(), v.clone());
            }
        }
        json!({
            "LaunchTemplateId": rec["LaunchTemplateId"],
            "LaunchTemplateName": rec["LaunchTemplateName"],
            "VersionNumber": number,
            "VersionDescription": b.get("VersionDescription").cloned().unwrap_or(Value::Null),
            "CreateTime": self.now_iso(),
            "CreatedBy": format!("arn:aws:iam::{}:root", Self::parent(ctx).0),
            "DefaultVersion": number == 1,
            "LaunchTemplateData": data,
        })
    }

    pub(crate) fn select_versions(rec: &CrudRecord, b: &Value) -> Result<Vec<Value>, CloudError> {
        let all = versions(rec);
        let default = rec.body["DefaultVersionNumber"].as_u64().unwrap_or(1);
        let latest = rec.body["LatestVersionNumber"].as_u64().unwrap_or(1);
        let wanted = strings(b.get("LaunchTemplateVersion"));
        let num = |s: &str| match s {
            "$Latest" => Some(latest),
            "$Default" => Some(default),
            n => n.parse().ok(),
        };
        let min = b.get("MinVersion").and_then(Value::as_str).and_then(num);
        let max = b.get("MaxVersion").and_then(Value::as_str).and_then(num);
        let mut out = Vec::new();
        if wanted.is_empty() {
            out = all
                .into_iter()
                .filter(|v| {
                    let n = v["VersionNumber"].as_u64().unwrap_or(0);
                    min.is_none_or(|m| n >= m) && max.is_none_or(|m| n <= m)
                })
                .collect();
        } else {
            for w in &wanted {
                let n = num(w)
                    .ok_or_else(|| invalid("InvalidLaunchTemplateVersion", "Invalid version"))?;
                let v = all
                    .iter()
                    .find(|v| v["VersionNumber"] == n)
                    .ok_or_else(|| {
                        CloudError::not_found(format!(
                            "Could not find launch template version {w} for template {}",
                            rec.name
                        ))
                        .with_code("InvalidLaunchTemplateId.VersionNotFound")
                    })?;
                out.push(v.clone());
            }
        }
        out.sort_by_key(|v| std::cmp::Reverse(v["VersionNumber"].as_u64()));
        Ok(out)
    }

    pub(crate) fn launch_template(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let render = |v: Value| Ok(self.render(ctx, TY, &v));
        match op {
            "CreateLaunchTemplate" => {
                let name = b["LaunchTemplateName"].as_str().unwrap_or_default();
                if name.is_empty() {
                    return Err(invalid(
                        "MissingParameter",
                        "The request must contain the parameter LaunchTemplateName",
                    ));
                }
                if self.by_name(ctx, name).is_some() {
                    return Err(invalid(
                        "InvalidLaunchTemplateName.AlreadyExistsException",
                        &format!("Launch template name already in use: {name}"),
                    ));
                }
                let id = self.id("lt");
                let tags: Vec<Value> = b["TagSpecification"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|s| s["ResourceType"] == "launch-template")
                    .flat_map(|s| s["Tag"].as_array().cloned().unwrap_or_default())
                    .collect();
                let mut body = json!({
                    "LaunchTemplateId": id,
                    "LaunchTemplateName": name,
                    "CreateTime": self.now_iso(),
                    "CreatedBy": format!("arn:aws:iam::{}:root", Self::parent(ctx).0),
                    "DefaultVersionNumber": 1,
                    "LatestVersionNumber": 1,
                    "Tags": tags,
                });
                let v = self.version(ctx, &body, 1, b, None);
                body["_versions"] = json!([v]);
                self.create(ctx, TY, &id, body.clone())?;
                let rec = self.get(ctx, TY, &id).ok_or_else(|| not_found_id(&id))?;
                render(json!({ "LaunchTemplate": summary(&rec) }))
            }
            "CreateLaunchTemplateVersion" => {
                let rec = self.template_of(ctx, b)?;
                let latest = rec.body["LatestVersionNumber"].as_u64().unwrap_or(1);
                let base = match b.get("SourceVersion").and_then(Value::as_str) {
                    Some(src) => {
                        let sel = json!({ "LaunchTemplateVersion": [src] });
                        let v = Self::select_versions(&rec, &sel)?;
                        v.first().map(|v| v["LaunchTemplateData"].clone())
                    }
                    None => None,
                };
                let mut v = self.version(ctx, &rec.body, latest + 1, b, base.as_ref());
                v["DefaultVersion"] = json!(false);
                let mut body = rec.body.clone();
                body["LatestVersionNumber"] = json!(latest + 1);
                if let Some(a) = body["_versions"].as_array_mut() {
                    a.push(v.clone());
                }
                self.save(ctx, rec, body)?;
                render(json!({ "LaunchTemplateVersion": v }))
            }
            "ModifyLaunchTemplate" => {
                let rec = self.template_of(ctx, b)?;
                let mut body = rec.body.clone();
                if let Some(d) = b.get("SetDefaultVersion").and_then(Value::as_str) {
                    let sel = json!({ "LaunchTemplateVersion": [d] });
                    let n = Self::select_versions(&rec, &sel)?[0]["VersionNumber"]
                        .as_u64()
                        .unwrap_or(1);
                    body["DefaultVersionNumber"] = json!(n);
                    if let Some(a) = body["_versions"].as_array_mut() {
                        for v in a {
                            v["DefaultVersion"] = json!(v["VersionNumber"] == n);
                        }
                    }
                }
                let rec = self.save(ctx, rec, body)?;
                render(json!({ "LaunchTemplate": summary(&rec) }))
            }
            "DescribeLaunchTemplates" => {
                let ids = strings(b.get("LaunchTemplateId"));
                let names = strings(b.get("LaunchTemplateName"));
                let mut recs = self
                    .generic
                    .engine()
                    .list(&ctx.sandbox, TY, &Self::parent(ctx).1);
                recs.sort_by_key(|r| r.created);
                if let Some(missing) = ids.iter().find(|i| !recs.iter().any(|r| r.name == **i)) {
                    return Err(not_found_id(missing));
                }
                if let Some(missing) = names.iter().find(|n| {
                    !recs
                        .iter()
                        .any(|r| r.body["LaunchTemplateName"] == n.as_str())
                }) {
                    return Err(not_found_name(missing));
                }
                let f = filters(input);
                let list: Vec<Value> = recs
                    .iter()
                    .filter(|r| ids.is_empty() || ids.contains(&r.name))
                    .filter(|r| {
                        names.is_empty()
                            || names
                                .iter()
                                .any(|n| r.body["LaunchTemplateName"] == n.as_str())
                    })
                    .map(summary)
                    .filter(|s| matches(s, &f))
                    .collect();
                render(json!({ "LaunchTemplates": list }))
            }
            "DescribeLaunchTemplateVersions" => {
                let recs = if b.get("LaunchTemplateId").is_some()
                    || b.get("LaunchTemplateName").is_some()
                {
                    vec![self.template_of(ctx, b)?]
                } else {
                    self.generic
                        .engine()
                        .list(&ctx.sandbox, TY, &Self::parent(ctx).1)
                };
                let mut out = Vec::new();
                for r in &recs {
                    out.extend(Self::select_versions(r, b)?);
                }
                render(json!({ "LaunchTemplateVersions": out }))
            }
            "DeleteLaunchTemplateVersions" => {
                let rec = self.template_of(ctx, b)?;
                let default = rec.body["DefaultVersionNumber"].clone();
                let mut body = rec.body.clone();
                let (mut ok, mut failed) = (Vec::new(), Vec::new());
                for w in strings(b.get("LaunchTemplateVersion")) {
                    let n: u64 = w.parse().unwrap_or(0);
                    let entry = json!({"LaunchTemplateId": rec.name, "LaunchTemplateName": rec.body["LaunchTemplateName"], "VersionNumber": n});
                    let exists = versions(&rec).iter().any(|v| v["VersionNumber"] == n);
                    if json!(n) == default || !exists {
                        let mut e = entry;
                        e["ResponseError"] = json!({"Code": if exists { "launchTemplateVersionIsDefault" } else { "launchTemplateVersionDoesNotExist" }, "Message": "Cannot delete"});
                        failed.push(e);
                    } else {
                        if let Some(a) = body["_versions"].as_array_mut() {
                            a.retain(|v| v["VersionNumber"] != n);
                        }
                        ok.push(entry);
                    }
                }
                self.save(ctx, rec, body)?;
                render(json!({
                    "SuccessfullyDeletedLaunchTemplateVersions": ok,
                    "UnsuccessfullyDeletedLaunchTemplateVersions": failed,
                }))
            }
            "DeleteLaunchTemplate" => {
                let rec = self.template_of(ctx, b)?;
                self.generic.engine().delete(&ctx.sandbox, TY, &rec.id);
                render(json!({ "LaunchTemplate": summary(&rec) }))
            }
            _ => Err(CloudError::not_implemented("ec2", op)),
        }
    }
}
