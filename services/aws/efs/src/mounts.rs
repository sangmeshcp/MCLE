//! Mount targets, each with a network interface in EC2, and access points.

use crate::{add_tags, bad, described, error, location, page, text, Efs, Record, Tags};
use mcle_cloud_aws::targets::{self, As, Call};
use mcle_sdk::{Body, CloudError, OpInput, RequestContext, ResourceId};
use serde_json::{json, Value};

const TARGET: &str = "mounttarget";
const ACCESS_POINT: &str = "accesspoint";

/// The first string under a member called `name`, in either case of its first letter.
fn find<'a>(v: &'a Value, name: &str) -> Option<&'a str> {
    match v {
        Value::Object(o) => o
            .iter()
            .find(|(k, v)| k.eq_ignore_ascii_case(name) && v.is_string())
            .and_then(|(_, v)| v.as_str())
            .or_else(|| o.values().find_map(|v| find(v, name))),
        Value::Array(a) => a.iter().find_map(|v| find(v, name)),
        _ => None,
    }
}

fn groups_of(b: &Value) -> Result<Vec<String>, CloudError> {
    let groups: Vec<String> = b["SecurityGroups"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|g| text(g).to_string())
        .collect();
    match groups.len() {
        0..=5 => Ok(groups),
        _ => Err(error(
            400,
            "SecurityGroupLimitExceeded",
            "a mount target takes at most 5 security groups",
        )),
    }
}

impl Efs {
    async fn ec2(
        &self,
        ctx: &RequestContext,
        op: &'static str,
        body: Value,
    ) -> Result<Value, CloudError> {
        let (account, region) = location(ctx);
        let who = As {
            sandbox: &ctx.sandbox,
            principal: ctx.principal.clone(),
            origin: ResourceId::Arn {
                partition: "aws".into(),
                service: "elasticfilesystem".into(),
                region: region.clone(),
                account: account.clone(),
                resource: "*".into(),
            },
            depth: 1,
        };
        let arn = format!("arn:aws:elasticfilesystem:{region}:{account}:*");
        let out = targets::invoke(&self.host, who, &arn, Call::new("ec2", op, body)).await?;
        Ok(match &out.body {
            Body::Json(v) => v.clone(),
            Body::Text { data, .. } => {
                mcle_cloud_aws::xml::parse(data.as_bytes()).unwrap_or(Value::Null)
            }
            _ => Value::Null,
        })
    }

    fn mount_target(&self, ctx: &RequestContext, id: &str) -> Result<Record, CloudError> {
        self.get(ctx, None, TARGET, id).ok_or_else(|| {
            error(
                404,
                "MountTargetNotFound",
                format!("Mount target '{id}' does not exist."),
            )
        })
    }

    pub(crate) async fn create_mount_target(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let fs = self.file_system(ctx, text(&b["FileSystemId"]))?;
        if b["IpAddressType"]
            .as_str()
            .is_some_and(|t| t != "IPV4_ONLY")
            || !b["Ipv6Address"].is_null()
        {
            return Err(bad("MCLE mount targets are IPv4 only"));
        }
        let subnet = text(&b["SubnetId"]);
        let missing = || {
            error(
                400,
                "SubnetNotFound",
                format!("The subnet '{subnet}' does not exist."),
            )
        };
        let found = self
            .ec2(ctx, "DescribeSubnets", json!({ "SubnetId": [subnet] }))
            .await
            .map_err(|_| missing())?;
        let (Some(vpc), Some(zone)) = (
            find(&found, "VpcId").map(String::from),
            find(&found, "AvailabilityZone").map(String::from),
        ) else {
            return Err(missing());
        };
        let fs_id = fs.view["FileSystemId"].clone();
        if let Some(only) = fs.view["AvailabilityZoneName"].as_str() {
            if only != zone {
                return Err(error(
                    400,
                    "AvailabilityZonesMismatch",
                    format!("the file system is in {only}, the subnet in {zone}"),
                ));
            }
        }
        for (_, other) in self.all(ctx, TARGET) {
            if other.view["FileSystemId"] != fs_id {
                continue;
            }
            if other.view["VpcId"] != vpc.as_str() {
                return Err(error(
                    409,
                    "MountTargetConflict",
                    "all mount targets of a file system are in one VPC",
                ));
            }
            if other.view["AvailabilityZoneName"] == zone.as_str() {
                return Err(error(
                    409,
                    "MountTargetConflict",
                    format!("the file system already has a mount target in {zone}"),
                ));
            }
        }
        let mut request = json!({
            "SubnetId": subnet,
            "Description": format!("EFS mount target for {}", text(&fs_id)),
        });
        let groups = groups_of(b)?;
        if !groups.is_empty() {
            request["SecurityGroupId"] = json!(groups);
        }
        if let Some(ip) = b["IpAddress"].as_str() {
            request["PrivateIpAddress"] = json!(ip);
        }
        let made = self.ec2(ctx, "CreateNetworkInterface", request).await?;
        let (Some(eni), Some(ip)) = (
            find(&made, "NetworkInterfaceId").map(String::from),
            find(&made, "PrivateIpAddress").map(String::from),
        ) else {
            return Err(CloudError::internal("EC2 made no network interface"));
        };
        let id = self.id("fsmt");
        let (account, _) = location(ctx);
        let view = json!({
            "OwnerId": account, "MountTargetId": id, "FileSystemId": fs_id, "SubnetId": subnet,
            "LifeCycleState": "available", "IpAddress": ip, "NetworkInterfaceId": eni,
            "AvailabilityZoneName": zone, "VpcId": vpc,
        });
        let mut r = Record {
            view,
            ..Record::default()
        };
        let groups = match groups.is_empty() {
            true => self.interface_groups(ctx, &eni).await?,
            false => groups,
        };
        r.settings.insert("groups".into(), json!(groups));
        self.put(ctx, None, TARGET, &id, &r)?;
        Ok(r.view)
    }

    /// The security groups EC2 gave an interface.
    async fn interface_groups(
        &self,
        ctx: &RequestContext,
        eni: &str,
    ) -> Result<Vec<String>, CloudError> {
        let found = self
            .ec2(
                ctx,
                "DescribeNetworkInterfaces",
                json!({ "NetworkInterfaceId": [eni] }),
            )
            .await?;
        Ok(find(&found, "GroupId")
            .map(String::from)
            .into_iter()
            .collect())
    }

    pub(crate) async fn delete_mount_target(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let id = input.param("MountTargetId").unwrap_or_default();
        let r = self.mount_target(ctx, id)?;
        let eni = r.view["NetworkInterfaceId"].clone();
        // The interface may already have been deleted through EC2.
        let _ = self
            .ec2(
                ctx,
                "DeleteNetworkInterface",
                json!({ "NetworkInterfaceId": eni }),
            )
            .await;
        self.delete(ctx, TARGET, id);
        Ok(json!({}))
    }

    pub(crate) async fn modify_groups(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let id = input.param("MountTargetId").unwrap_or_default();
        let mut r = self.mount_target(ctx, id)?;
        let groups = groups_of(&input.body)?;
        if groups.is_empty() {
            return Err(bad("SecurityGroups is required"));
        }
        self.ec2(
            ctx,
            "ModifyNetworkInterfaceAttribute",
            json!({
                "NetworkInterfaceId": r.view["NetworkInterfaceId"], "SecurityGroupId": groups,
            }),
        )
        .await?;
        r.settings.insert("groups".into(), json!(groups));
        self.put(ctx, None, TARGET, id, &r)?;
        Ok(json!({}))
    }

    pub(crate) fn access_point(
        &self,
        ctx: &RequestContext,
        id: &str,
    ) -> Result<Record, CloudError> {
        let id = id.rsplit('/').next().unwrap_or_default();
        self.get(ctx, None, ACCESS_POINT, id).ok_or_else(|| {
            error(
                404,
                "AccessPointNotFound",
                format!("Access point '{id}' does not exist."),
            )
        })
    }

    pub(crate) fn mount_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Option<Result<Value, CloudError>> {
        Some(match op {
            "DescribeMountTargets" => self.describe_targets(ctx, input),
            "DescribeMountTargetSecurityGroups" => self
                .mount_target(ctx, input.param("MountTargetId").unwrap_or_default())
                .map(|r| json!({ "SecurityGroups": r.settings.get("groups") })),
            "CreateAccessPoint" => self.create_access_point(ctx, &input.body),
            "DescribeAccessPoints" => self.describe_access_points(ctx, input),
            "DeleteAccessPoint" => {
                let id = input.param("AccessPointId").unwrap_or_default();
                self.access_point(ctx, id).map(|r| {
                    self.delete(ctx, ACCESS_POINT, text(&r.view["AccessPointId"]));
                    json!({})
                })
            }
            _ => return None,
        })
    }

    fn describe_targets(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let fs = match (input.query("FileSystemId"), input.query("AccessPointId")) {
            (Some(fs), None) => Some(self.file_system(ctx, fs)?.view["FileSystemId"].clone()),
            (None, Some(ap)) => Some(self.access_point(ctx, ap)?.view["FileSystemId"].clone()),
            (None, None) => None,
            _ => return Err(bad("give one of FileSystemId and AccessPointId")),
        };
        let id = input.query("MountTargetId");
        if let Some(id) = id {
            self.mount_target(ctx, id)?;
        }
        if fs.is_none() && id.is_none() {
            return Err(bad(
                "FileSystemId, MountTargetId or AccessPointId is required",
            ));
        }
        let items = self
            .all(ctx, TARGET)
            .into_iter()
            .filter(|(k, r)| {
                id.is_none_or(|id| id == k)
                    && fs.as_ref().is_none_or(|fs| r.view["FileSystemId"] == *fs)
            })
            .map(|(k, r)| (k, r.view))
            .collect();
        let (list, next) = page(input, "MaxItems", "Marker", items)?;
        let mut out = json!({ "MountTargets": list });
        if let Some(next) = next {
            out["NextMarker"] = json!(next);
        }
        Ok(out)
    }

    fn create_access_point(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let fs = self.file_system(ctx, text(&b["FileSystemId"]))?;
        let token = text(&b["ClientToken"]);
        if token.is_empty() || token.len() > 64 {
            return Err(bad("ClientToken is 1 to 64 characters"));
        }
        let made = self
            .all(ctx, ACCESS_POINT)
            .into_iter()
            .find(|(_, r)| r.view["ClientToken"] == token);
        if let Some((id, _)) = made {
            let code = "AccessPointAlreadyExists";
            return Err(
                error(409, code, format!("access point '{id}' already exists"))
                    .with_details(json!({ "ErrorCode": code, "AccessPointId": id })),
            );
        }
        let posix = &b["PosixUser"];
        if !posix.is_null() && (posix["Uid"].as_u64().is_none() || posix["Gid"].as_u64().is_none())
        {
            return Err(bad("PosixUser needs Uid and Gid"));
        }
        let mut root = b["RootDirectory"].clone();
        if root.is_null() {
            root = json!({});
        }
        if root["Path"].is_null() {
            root["Path"] = json!("/");
        }
        let path = text(&root["Path"]);
        if !path.starts_with('/') || path.len() > 100 || path.matches('/').count() > 4 {
            return Err(bad(
                "Path starts with /, has at most four directories and 100 characters",
            ));
        }
        let mut tags = Tags::new();
        add_tags(&mut tags, &b["Tags"])?;
        let id = self.id("fsap");
        let (account, region) = location(ctx);
        let mut view = json!({
            "AccessPointId": id, "ClientToken": token,
            "AccessPointArn":
                format!("arn:aws:elasticfilesystem:{region}:{account}:access-point/{id}"),
            "FileSystemId": fs.view["FileSystemId"], "OwnerId": account,
            "LifeCycleState": "available", "RootDirectory": root,
        });
        if !posix.is_null() {
            view["PosixUser"] = posix.clone();
        }
        let r = Record {
            view,
            tags,
            ..Record::default()
        };
        self.put(ctx, None, ACCESS_POINT, &id, &r)?;
        Ok(described(&r))
    }

    fn describe_access_points(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let id = input.query("AccessPointId");
        let fs = input.query("FileSystemId");
        let id = match id {
            Some(id) => Some(self.access_point(ctx, id)?.view["AccessPointId"].clone()),
            None => None,
        };
        let fs = match fs {
            Some(fs) => Some(self.file_system(ctx, fs)?.view["FileSystemId"].clone()),
            None => None,
        };
        let items = self
            .all(ctx, ACCESS_POINT)
            .into_iter()
            .filter(|(_, r)| {
                id.as_ref().is_none_or(|id| r.view["AccessPointId"] == *id)
                    && fs.as_ref().is_none_or(|fs| r.view["FileSystemId"] == *fs)
            })
            .map(|(k, r)| (k, described(&r)))
            .collect();
        let (list, next) = page(input, "MaxResults", "NextToken", items)?;
        let mut out = json!({ "AccessPoints": list });
        if let Some(next) = next {
            out["NextToken"] = json!(next);
        }
        Ok(out)
    }
}
