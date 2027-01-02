//! Access points and multi-region access points.

use crate::{el, err, invalid, list, not_found, opt_el, xml, Control};
use mcle_s3::points::is_public;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, OpOutput};
use serde_json::{json, Value};

const BLOCKS: [&str; 4] = [
    "BlockPublicAcls",
    "IgnorePublicAcls",
    "BlockPublicPolicy",
    "RestrictPublicBuckets",
];

/// Block Public Access as sent, each setting on unless turned off.
fn public_access_block(sent: &Value) -> Value {
    Value::Object(
        BLOCKS
            .iter()
            .map(|name| {
                let on = match &sent[*name] {
                    Value::Bool(b) => *b,
                    Value::String(s) => s != "false",
                    _ => true,
                };
                (name.to_string(), json!(on))
            })
            .collect(),
    )
}

fn block_xml(block: &Value) -> String {
    let members: String = BLOCKS
        .iter()
        .map(|name| el(name, &(block[*name] == true).to_string()))
        .collect();
    format!("<PublicAccessBlockConfiguration>{members}</PublicAccessBlockConfiguration>")
}

fn refuse_public(point: &Value, policy: &str) -> Result<(), CloudError> {
    serde_json::from_str::<Value>(policy)
        .map_err(|_| invalid("MalformedPolicy", "Policies must be valid JSON"))?;
    if point["PublicAccessBlock"]["BlockPublicPolicy"] == true && is_public(policy) {
        return Err(err(
            ErrorKind::AccessDenied,
            "AccessDenied",
            "The policy grants public access, which the access point's Block Public Access settings forbid",
        ));
    }
    Ok(())
}

fn point_body(point: &Value) -> String {
    let vpc = point["VpcId"]
        .as_str()
        .map(|v| format!("<VpcConfiguration>{}</VpcConfiguration>", el("VpcId", v)))
        .unwrap_or_default();
    format!(
        "{}{}{}{}{}{}{vpc}",
        opt_el("Name", &point["Name"]),
        opt_el("Bucket", &point["Bucket"]),
        opt_el("NetworkOrigin", &point["NetworkOrigin"]),
        opt_el("Alias", &point["Alias"]),
        opt_el("AccessPointArn", &point["Arn"]),
        opt_el("BucketAccountId", &point["Account"]),
    )
}

impl Control<'_> {
    pub(crate) fn point_key(&self, name: &str) -> String {
        format!("{}/{}/{name}", self.account, self.region)
    }

    pub(crate) fn access_point(&self, name: &str) -> Result<Value, CloudError> {
        self.points
            .access
            .get(&self.sb, &self.point_key(name))
            .ok_or_else(|| {
                not_found(
                    "NoSuchAccessPoint",
                    "The specified accesspoint does not exist",
                )
            })
    }

    pub(crate) fn save_point(&self, point: &Value) -> Result<(), CloudError> {
        let name = point["Name"].as_str().unwrap_or_default();
        self.points
            .access
            .put(&self.sb, &self.point_key(name), point)
    }

    fn create_access_point(&self, input: &OpInput) -> Result<OpOutput, CloudError> {
        let body = input
            .body
            .get("CreateAccessPointRequest")
            .unwrap_or(&input.body);
        let name = input.param("Name").unwrap_or_default();
        let edge = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
        if !(3..=50).contains(&name.len())
            || !name.starts_with(edge)
            || !name.ends_with(edge)
            || !name.chars().all(|c| edge(c) || c == '-')
            || name.ends_with("-s3alias")
        {
            return Err(invalid(
                "InvalidRequest",
                "Your Amazon S3 AccessPoint name is invalid",
            ));
        }
        if body.get("Scope").is_some() {
            return Err(invalid(
                "InvalidRequest",
                "MCLE does not support access point scopes, which are for directory buckets",
            ));
        }
        let bucket = body["Bucket"].as_str().unwrap_or_default();
        if body["BucketAccountId"]
            .as_str()
            .is_some_and(|a| a != self.account)
        {
            return Err(invalid(
                "InvalidRequest",
                "MCLE creates access points only for buckets of the caller's account",
            ));
        }
        let record = format!("{}/{}/{bucket}", self.account, self.region);
        if self.engine.get(&self.sb, "bucket", &record).is_none() {
            return Err(not_found(
                "NoSuchBucket",
                "The specified bucket does not exist",
            ));
        }
        let vpc = body
            .pointer("/VpcConfiguration/VpcId")
            .and_then(Value::as_str);
        if body.get("VpcConfiguration").is_some() && vpc.is_none() {
            return Err(invalid("InvalidRequest", "VpcConfiguration needs a VpcId"));
        }
        let random = self.host.ids.uuid().simple().to_string();
        let alias = format!(
            "{}-{random}{}-s3alias",
            &name[..name.len().min(20)],
            &self.host.ids.uuid().simple().to_string()[..2]
        );
        let point = json!({
            "Name": name,
            "Bucket": bucket,
            "Account": self.account,
            "Region": self.region,
            "Arn": format!("arn:aws:s3:{}:{}:accesspoint/{name}", self.region, self.account),
            "Alias": alias,
            "NetworkOrigin": if vpc.is_some() { "VPC" } else { "Internet" },
            "VpcId": vpc,
            "PublicAccessBlock": public_access_block(&body["PublicAccessBlockConfiguration"]),
            "Created": self.now(),
            "Tags": list(body.get("Tags"), "Tag"),
        });
        if !self
            .points
            .access
            .insert_new(&self.sb, &self.point_key(name), &point)?
        {
            return Err(err(
                ErrorKind::Conflict,
                "AccessPointAlreadyOwnedByYou",
                "An access point with this name already exists",
            ));
        }
        Ok(xml(
            "CreateAccessPointResult",
            format!(
                "{}{}",
                opt_el("AccessPointArn", &point["Arn"]),
                opt_el("Alias", &point["Alias"])
            ),
        ))
    }

    pub(crate) fn access_points(&self, op: &str, input: &OpInput) -> Result<OpOutput, CloudError> {
        let name = input.param("Name").unwrap_or_default();
        match op {
            "CreateAccessPoint" => self.create_access_point(input),
            "GetAccessPoint" => {
                let p = self.access_point(name)?;
                Ok(xml(
                    "GetAccessPointResult",
                    format!(
                        "{}{}{}",
                        point_body(&p),
                        block_xml(&p["PublicAccessBlock"]),
                        opt_el("CreationDate", &p["Created"])
                    ),
                ))
            }
            "ListAccessPoints" => {
                let bucket = input.query("bucket");
                let points = self
                    .points
                    .access
                    .list(&self.sb, &format!("{}/{}/", self.account, self.region))
                    .into_iter()
                    .filter(|(_, p)| bucket.is_none_or(|b| p["Bucket"] == b))
                    .collect();
                let (page, next) = self.page(points, input)?;
                let items: String = page
                    .iter()
                    .map(|p| format!("<AccessPoint>{}</AccessPoint>", point_body(p)))
                    .collect();
                Ok(xml(
                    "ListAccessPointsResult",
                    format!("<AccessPointList>{items}</AccessPointList>{next}"),
                ))
            }
            "DeleteAccessPoint" => {
                self.access_point(name)?;
                self.points.access.delete(&self.sb, &self.point_key(name));
                Ok(OpOutput::empty(204))
            }
            "PutAccessPointPolicy" => {
                let mut p = self.access_point(name)?;
                let body = input
                    .body
                    .get("PutAccessPointPolicyRequest")
                    .unwrap_or(&input.body);
                let policy = body["Policy"]
                    .as_str()
                    .ok_or_else(|| invalid("MalformedPolicy", "Policy is required"))?;
                refuse_public(&p, policy)?;
                p["Policy"] = json!(policy);
                self.save_point(&p)?;
                Ok(OpOutput::empty(200))
            }
            "DeleteAccessPointPolicy" => {
                let mut p = self.access_point(name)?;
                if let Some(o) = p.as_object_mut() {
                    o.remove("Policy");
                }
                self.save_point(&p)?;
                Ok(OpOutput::empty(204))
            }
            "GetAccessPointPolicy" | "GetAccessPointPolicyStatus" => {
                let p = self.access_point(name)?;
                let policy = p["Policy"].as_str().ok_or_else(|| {
                    not_found(
                        "NoSuchAccessPointPolicy",
                        "The specified accesspoint does not have a policy",
                    )
                })?;
                Ok(match op {
                    "GetAccessPointPolicy" => {
                        xml("GetAccessPointPolicyResult", el("Policy", policy))
                    }
                    _ => xml(
                        "GetAccessPointPolicyStatusResult",
                        format!(
                            "<PolicyStatus>{}</PolicyStatus>",
                            el("IsPublic", &is_public(policy).to_string())
                        ),
                    ),
                })
            }
            _ => Err(CloudError::internal(op)),
        }
    }

    fn multi_region(&self, name: &str) -> Result<Value, CloudError> {
        self.points
            .multi_region
            .get(&self.sb, &format!("{}/{name}", self.account))
            .ok_or_else(|| {
                not_found(
                    "NoSuchMultiRegionAccessPoint",
                    "The specified multi-region access point does not exist",
                )
            })
    }

    /// The region of the caller's bucket `name`.
    fn bucket_region(&self, name: &str) -> Option<String> {
        self.engine
            .list(&self.sb, "bucket", "")
            .into_iter()
            .find_map(|r| {
                let mut parts = r.id.splitn(3, '/');
                let (account, region, bucket) = (parts.next()?, parts.next()?, parts.next()?);
                (account == self.account && bucket == name).then(|| region.to_string())
            })
    }

    /// Records a finished asynchronous request and answers with its token.
    fn asynchronous(
        &self,
        root: &str,
        operation: &str,
        name: &str,
        regions: &[Value],
    ) -> Result<OpOutput, CloudError> {
        let token = self.host.ids.uuid().simple().to_string();
        let action = operation.split('/').next_back().unwrap_or_default();
        let arn = format!(
            "arn:aws:s3:us-west-2:{}:async-request/mrap/{action}/{token}",
            self.account
        );
        let record = json!({
            "Operation": operation,
            "Name": name,
            "Created": self.now(),
            "Regions": regions.iter().filter_map(|r| r["Region"].as_str()).collect::<Vec<_>>(),
        });
        self.requests
            .put(&self.sb, &format!("{}/{token}", self.account), &record)?;
        Ok(xml(root, el("RequestTokenARN", &arn)))
    }

    pub(crate) fn multi_region_points(
        &self,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let root = format!("{op}Request");
        let body = input.body.get(&root).unwrap_or(&input.body);
        let details = &body["Details"];
        let named = details["Name"].as_str().unwrap_or_default();
        let param = input.param("Name").unwrap_or_default();
        match op {
            "CreateMultiRegionAccessPoint" => {
                let edge = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
                if !(3..=50).contains(&named.len())
                    || !named.starts_with(edge)
                    || !named.ends_with(edge)
                    || !named.chars().all(|c| edge(c) || c == '-')
                {
                    return Err(invalid(
                        "InvalidRequest",
                        "The multi-region access point name is invalid",
                    ));
                }
                let mut regions = Vec::new();
                for r in list(details.get("Regions"), "Region") {
                    let bucket = r["Bucket"].as_str().unwrap_or_default().to_string();
                    let region = self.bucket_region(&bucket).ok_or_else(|| {
                        not_found("NoSuchBucket", "The specified bucket does not exist")
                    })?;
                    if regions
                        .iter()
                        .any(|x: &Value| x["Region"] == region.as_str())
                    {
                        return Err(invalid(
                            "InvalidRequest",
                            "A multi-region access point takes one bucket per region",
                        ));
                    }
                    regions.push(
                        json!({"Bucket": bucket, "Region": region, "BucketAccountId": self.account}),
                    );
                }
                if regions.is_empty() || regions.len() > 17 {
                    return Err(invalid(
                        "InvalidRequest",
                        "Between 1 and 17 regions are needed",
                    ));
                }
                let random = self.host.ids.uuid().simple().to_string();
                let alias = format!("m{}.mrap", &random[..12]);
                let record = json!({
                    "Name": named,
                    "Alias": alias,
                    "Arn": format!("arn:aws:s3::{}:accesspoint/{alias}", self.account),
                    "Regions": regions,
                    "PublicAccessBlock": public_access_block(&details["PublicAccessBlock"]),
                    "Created": self.now(),
                });
                let key = format!("{}/{named}", self.account);
                if !self
                    .points
                    .multi_region
                    .insert_new(&self.sb, &key, &record)?
                {
                    return Err(err(
                        ErrorKind::Conflict,
                        "MultiRegionAccessPointAlreadyOwnedByYou",
                        "A multi-region access point with this name already exists",
                    ));
                }
                self.asynchronous(
                    "CreateMultiRegionAccessPointResult",
                    "s3control:CreateMultiRegionAccessPoint/create",
                    named,
                    &regions,
                )
            }
            "DeleteMultiRegionAccessPoint" => {
                let record = self.multi_region(named)?;
                self.points
                    .multi_region
                    .delete(&self.sb, &format!("{}/{named}", self.account));
                self.asynchronous(
                    "DeleteMultiRegionAccessPointResult",
                    "s3control:DeleteMultiRegionAccessPoint/delete",
                    named,
                    record["Regions"].as_array().map_or(&[], Vec::as_slice),
                )
            }
            "PutMultiRegionAccessPointPolicy" => {
                let mut record = self.multi_region(named)?;
                let policy = details["Policy"]
                    .as_str()
                    .ok_or_else(|| invalid("MalformedPolicy", "Policy is required"))?;
                refuse_public(&record, policy)?;
                record["Policy"] = json!(policy);
                let key = format!("{}/{named}", self.account);
                self.points.multi_region.put(&self.sb, &key, &record)?;
                let regions = record["Regions"].as_array().cloned().unwrap_or_default();
                self.asynchronous(
                    "PutMultiRegionAccessPointPolicyResult",
                    "s3control:PutMultiRegionAccessPointPolicy/put-policy",
                    named,
                    &regions,
                )
            }
            "DescribeMultiRegionAccessPointOperation" => {
                let arn = mcle_sdk::util::percent_decode(
                    input.param("RequestTokenARN").unwrap_or_default(),
                );
                let token = arn.rsplit('/').next().unwrap_or_default();
                let r = self
                    .requests
                    .get(&self.sb, &format!("{}/{token}", self.account))
                    .ok_or_else(|| {
                        not_found("NoSuchAsyncRequest", "The specified request does not exist")
                    })?;
                let regions: String = r["Regions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(|n| {
                        format!(
                            "<Region>{}{}</Region>",
                            el("Name", n),
                            el("RequestStatus", "SUCCEEDED")
                        )
                    })
                    .collect();
                Ok(xml(
                    "DescribeMultiRegionAccessPointOperationResult",
                    format!(
                        "<AsyncOperation>{}{}{}{}<ResponseDetails><MultiRegionAccessPointDetails><Regions>{regions}</Regions></MultiRegionAccessPointDetails></ResponseDetails></AsyncOperation>",
                        opt_el("CreationTime", &r["Created"]),
                        el("Operation", r["Operation"].as_str().unwrap_or_default().split(['/', ':']).nth(1).unwrap_or_default()),
                        el("RequestTokenARN", &arn),
                        el("RequestStatus", "SUCCEEDED"),
                    ),
                ))
            }
            "GetMultiRegionAccessPoint" => {
                let record = self.multi_region(param)?;
                Ok(xml(
                    "GetMultiRegionAccessPointResult",
                    format!("<AccessPoint>{}</AccessPoint>", multi_region_xml(&record)),
                ))
            }
            "ListMultiRegionAccessPoints" => {
                let all = self
                    .points
                    .multi_region
                    .list(&self.sb, &format!("{}/", self.account));
                let (page, next) = self.page(all, input)?;
                let items: String = page
                    .iter()
                    .map(|r| format!("<AccessPoint>{}</AccessPoint>", multi_region_xml(r)))
                    .collect();
                Ok(xml(
                    "ListMultiRegionAccessPointsResult",
                    format!("<AccessPoints>{items}</AccessPoints>{next}"),
                ))
            }
            "GetMultiRegionAccessPointPolicy" | "GetMultiRegionAccessPointPolicyStatus" => {
                let record = self.multi_region(param)?;
                let policy = record["Policy"].as_str().unwrap_or_default();
                Ok(match op {
                    "GetMultiRegionAccessPointPolicy" => xml(
                        "GetMultiRegionAccessPointPolicyResult",
                        format!(
                            "<Policy><Established>{}</Established></Policy>",
                            el("Policy", policy)
                        ),
                    ),
                    _ => xml(
                        "GetMultiRegionAccessPointPolicyStatusResult",
                        format!(
                            "<Established>{}</Established>",
                            el("IsPublic", &is_public(policy).to_string())
                        ),
                    ),
                })
            }
            _ => Err(CloudError::internal(op)),
        }
    }
}

fn multi_region_xml(r: &Value) -> String {
    let regions: String = r["Regions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|x| {
            format!(
                "<Region>{}{}{}</Region>",
                opt_el("Bucket", &x["Bucket"]),
                opt_el("Region", &x["Region"]),
                opt_el("BucketAccountId", &x["BucketAccountId"])
            )
        })
        .collect();
    format!(
        "{}{}{}{}<Status>READY</Status><Regions>{regions}</Regions>",
        opt_el("Name", &r["Name"]),
        opt_el("Alias", &r["Alias"]),
        opt_el("CreatedAt", &r["Created"]),
        block_xml(&r["PublicAccessBlock"])
            .replace("PublicAccessBlockConfiguration", "PublicAccessBlock"),
    )
}
