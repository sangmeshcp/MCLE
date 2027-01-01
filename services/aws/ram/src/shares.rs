//! Resource shares, their associations and the invitations they send.

use crate::{add_tags, error, invalid, listing, location, strings, tag_list, text, Ram};
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Value};

const PRINCIPAL: &str = "PRINCIPAL";
const RESOURCE: &str = "RESOURCE";

fn account_id(s: &str) -> bool {
    s.len() == 12 && s.bytes().all(|c| c.is_ascii_digit())
}

/// The account a principal belongs to, when it is one account.
fn principal_account(p: &str) -> Option<&str> {
    if account_id(p) {
        return Some(p);
    }
    let mut parts = p.split(':');
    (parts.nth(2) == Some("iam"))
        .then(|| parts.nth(1))
        .flatten()
}

fn organization(p: &str) -> bool {
    p.starts_with("arn:aws:organizations::")
}

/// `ec2:TransitGateway` for an ARN of a `transit-gateway`.
fn resource_type(arn: &str) -> String {
    let mut parts = arn.splitn(6, ':');
    let service = parts.nth(2).unwrap_or_default();
    let resource = parts.nth(2).unwrap_or_default();
    let kind = resource.split(['/', ':']).next().unwrap_or_default();
    let camel: String = kind
        .split('-')
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(first) => first.to_ascii_uppercase().to_string() + c.as_str(),
                None => String::new(),
            }
        })
        .collect();
    format!("{service}:{camel}")
}

/// A share as the API describes it.
fn view(share: &Value) -> Value {
    let mut out = share["view"].clone();
    out["tags"] = tag_list(&share["tags"]);
    out
}

fn association(share: &Value, a: &Value) -> Value {
    let mut out = a.clone();
    out["resourceShareArn"] = share["view"]["resourceShareArn"].clone();
    out["resourceShareName"] = share["view"]["name"].clone();
    out
}

fn live<'a>(share: &'a Value, kind: &'a str) -> impl Iterator<Item = &'a Value> {
    share["associations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(move |a| a["associationType"] == kind && a["status"] != "DISASSOCIATED")
}

/// Whether the share is one `account` was given access to.
fn shared_with(share: &Value, account: &str) -> bool {
    share["view"]["owningAccountId"] != account
        && live(share, PRINCIPAL).any(|a| {
            a["status"] == "ASSOCIATED"
                && principal_account(text(&a["associatedEntity"])) == Some(account)
        })
}

fn id_of(arn: &str) -> &str {
    arn.rsplit('/').next().unwrap_or_default()
}

impl Ram {
    /// The caller's own share named by `arn`.
    fn own_share(&self, ctx: &RequestContext, arn: &Value) -> Result<Value, CloudError> {
        let arn = text(arn);
        if !arn.starts_with("arn:") {
            return Err(error(
                "MalformedArnException",
                format!("{arn} is not an ARN"),
            ));
        }
        let share = self
            .get(ctx, "share", id_of(arn))
            .filter(|s| {
                s["view"]["resourceShareArn"] == arn
                    && s["view"]["owningAccountId"] == location(ctx).0
            })
            .ok_or_else(|| error("UnknownResourceException", format!("{arn} does not exist")))?;
        match share["view"]["status"] == "DELETED" {
            true => Err(error(
                "InvalidStateTransitionException",
                "the resource share has been deleted",
            )),
            false => Ok(share),
        }
    }

    fn save_share(&self, ctx: &RequestContext, share: &mut Value) -> Result<(), CloudError> {
        share["view"]["lastUpdatedTime"] = json!(self.now());
        let id = id_of(text(&share["view"]["resourceShareArn"])).to_string();
        self.put(ctx, "share", &id, share)
    }

    pub(crate) fn share_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Option<Result<Value, CloudError>> {
        Some(match op {
            "CreateResourceShare" => self.create_share(ctx, b),
            "UpdateResourceShare" => self.update_share(ctx, b),
            "DeleteResourceShare" => self.delete_share(ctx, b),
            "AssociateResourceShare" => self.associate(ctx, b),
            "DisassociateResourceShare" => self.disassociate(ctx, b),
            "GetResourceShares" => self.list_shares(ctx, b),
            "GetResourceShareAssociations" => self.list_associations(ctx, b),
            "GetResourceShareInvitations" => self.list_invitations(ctx, b),
            "AcceptResourceShareInvitation" => self.answer(ctx, b, "ACCEPTED"),
            "RejectResourceShareInvitation" => self.answer(ctx, b, "REJECTED"),
            "ListResources" => self.list_resources(ctx, b),
            "ListResourceTypes" => self.list_types(b),
            "EnableSharingWithAwsOrganization" => self
                .put(ctx, "organization", &location(ctx).0, &json!(true))
                .map(|()| json!({ "returnValue": true })),
            _ => return None,
        })
    }

    /// Adds principals and resources to a share, inviting the accounts that have to accept.
    fn add(
        &self,
        ctx: &RequestContext,
        share: &mut Value,
        b: &Value,
    ) -> Result<Vec<Value>, CloudError> {
        let (account, region) = location(ctx);
        let organizations = self.get(ctx, "organization", &account).is_some();
        let external_allowed = share["view"]["allowExternalPrincipals"] == true;
        let mut wanted: Vec<(&str, &str, bool)> = Vec::new();
        for p in strings(&b["principals"]) {
            let external = match principal_account(p) {
                Some(a) => a != account,
                None if organization(p) && organizations => false,
                None if organization(p) => {
                    return Err(error(
                        "OperationNotPermittedException",
                        "sharing with AWS Organizations is not enabled",
                    ))
                }
                None => return Err(invalid(format!("{p} is not a principal MCLE supports"))),
            };
            if external && !external_allowed {
                return Err(error(
                    "OperationNotPermittedException",
                    "the share does not allow external principals",
                ));
            }
            wanted.push((p, PRINCIPAL, external));
        }
        for r in strings(&b["resourceArns"]) {
            let parts: Vec<&str> = r.splitn(6, ':').collect();
            if parts.len() != 6 || parts[0] != "arn" || parts[5].is_empty() {
                return Err(error("MalformedArnException", format!("{r} is not an ARN")));
            }
            let elsewhere = !parts[3].is_empty() && parts[3] != region;
            if (!parts[4].is_empty() && parts[4] != account) || elsewhere {
                return Err(error(
                    "OperationNotPermittedException",
                    format!("{r} is not owned by this account in this region"),
                ));
            }
            wanted.push((r, RESOURCE, false));
        }
        let now = self.now();
        let mut added = Vec::new();
        let mut invited: Vec<String> = Vec::new();
        for (entity, kind, external) in wanted {
            if live(share, kind).any(|a| a["associatedEntity"] == entity) {
                continue;
            }
            let a = json!({
                "associatedEntity": entity, "associationType": kind, "external": external,
                "status": if external { "ASSOCIATING" } else { "ASSOCIATED" },
                "creationTime": now, "lastUpdatedTime": now,
            });
            if let Some(list) = share["associations"].as_array_mut() {
                list.retain(|x| x["associatedEntity"] != entity);
                list.push(a.clone());
            }
            if let Some(to) = principal_account(entity).filter(|_| external) {
                invited.push(to.to_string());
            }
            added.push(association(share, &a));
        }
        invited.sort();
        invited.dedup();
        for to in invited {
            let id = self.host.ids.uuid().to_string();
            let invitation = json!({
                "resourceShareInvitationArn":
                    self.arn(ctx, &format!("resource-share-invitation/{id}")),
                "resourceShareName": share["view"]["name"],
                "resourceShareArn": share["view"]["resourceShareArn"],
                "senderAccountId": account, "receiverAccountId": to,
                "invitationTimestamp": now, "status": "PENDING",
            });
            self.put(ctx, "invitation", &id, &invitation)?;
        }
        Ok(added)
    }

    fn create_share(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let (account, _) = location(ctx);
        let name = text(&b["name"]);
        if name.is_empty() {
            return Err(invalid("name is required"));
        }
        for member in [
            "sources",
            "permissionTemplateParameters",
            "resourceShareConfiguration",
        ] {
            if !b[member].is_null() && b[member].as_array().is_none_or(|a| !a.is_empty()) {
                return Err(invalid(format!("MCLE does not support {member}")));
            }
        }
        let token = text(&b["clientToken"]);
        if !token.is_empty() {
            if let Some(made) = self
                .all(ctx, "share")
                .into_iter()
                .find(|s| s["token"] == token && s["view"]["owningAccountId"] == account)
            {
                return match made["view"]["name"] == name {
                    true => Ok(json!({ "resourceShare": view(&made), "clientToken": token })),
                    false => Err(error(
                        "IdempotentParameterMismatchException",
                        "the clientToken was used with other parameters",
                    )),
                };
            }
        }
        let permissions = strings(&b["permissionArns"]);
        for arn in &permissions {
            self.own_permission(ctx, arn)?;
        }
        let id = self.host.ids.uuid().to_string();
        let now = self.now();
        let mut share = json!({
            "view": {
                "resourceShareArn": self.arn(ctx, &format!("resource-share/{id}")),
                "name": name, "owningAccountId": account, "status": "ACTIVE",
                "allowExternalPrincipals": b["allowExternalPrincipals"] != false,
                "featureSet": "STANDARD", "creationTime": now,
            },
            "tags": {}, "associations": [], "permissions": permissions, "token": token,
        });
        add_tags(&mut share["tags"], &b["tags"])?;
        self.add(ctx, &mut share, b)?;
        self.save_share(ctx, &mut share)?;
        let mut out = json!({ "resourceShare": view(&share) });
        if !token.is_empty() {
            out["clientToken"] = json!(token);
        }
        Ok(out)
    }

    fn update_share(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let mut share = self.own_share(ctx, &b["resourceShareArn"])?;
        if !b["resourceShareConfiguration"].is_null() {
            return Err(invalid("MCLE does not support resourceShareConfiguration"));
        }
        if let Some(name) = b["name"].as_str().filter(|n| !n.is_empty()) {
            share["view"]["name"] = json!(name);
        }
        if let Some(allow) = b["allowExternalPrincipals"].as_bool() {
            if !allow && live(&share, PRINCIPAL).any(|a| a["external"] == true) {
                return Err(error(
                    "OperationNotPermittedException",
                    "disassociate the external principals first",
                ));
            }
            share["view"]["allowExternalPrincipals"] = json!(allow);
        }
        self.save_share(ctx, &mut share)?;
        Ok(json!({ "resourceShare": view(&share) }))
    }

    /// Marks the share's open invitations to `to`, or to anyone, as expired.
    fn expire(
        &self,
        ctx: &RequestContext,
        share: &Value,
        to: Option<&str>,
    ) -> Result<(), CloudError> {
        for mut i in self.all(ctx, "invitation") {
            let mine = i["resourceShareArn"] == share["view"]["resourceShareArn"]
                && i["status"] == "PENDING"
                && to.is_none_or(|to| i["receiverAccountId"] == to);
            if mine {
                i["status"] = json!("EXPIRED");
                let id = id_of(text(&i["resourceShareInvitationArn"])).to_string();
                self.put(ctx, "invitation", &id, &i)?;
            }
        }
        Ok(())
    }

    fn delete_share(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let mut share = self.own_share(ctx, &b["resourceShareArn"])?;
        self.expire(ctx, &share, None)?;
        share["view"]["status"] = json!("DELETED");
        for a in share["associations"].as_array_mut().into_iter().flatten() {
            a["status"] = json!("DISASSOCIATED");
        }
        self.save_share(ctx, &mut share)?;
        Ok(json!({ "returnValue": true }))
    }

    fn associate(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let mut share = self.own_share(ctx, &b["resourceShareArn"])?;
        if b["sources"].as_array().is_some_and(|a| !a.is_empty()) {
            return Err(invalid("MCLE does not support sources"));
        }
        let added = self.add(ctx, &mut share, b)?;
        self.save_share(ctx, &mut share)?;
        Ok(json!({ "resourceShareAssociations": added }))
    }

    fn disassociate(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let mut share = self.own_share(ctx, &b["resourceShareArn"])?;
        if b["sources"].as_array().is_some_and(|a| !a.is_empty()) {
            return Err(invalid("MCLE does not support sources"));
        }
        let mut entities = strings(&b["principals"]);
        entities.extend(strings(&b["resourceArns"]));
        for e in &entities {
            let found = [PRINCIPAL, RESOURCE]
                .iter()
                .any(|k| live(&share, k).any(|a| a["associatedEntity"] == *e));
            if !found {
                return Err(error(
                    "UnknownResourceException",
                    format!("{e} is not associated with the share"),
                ));
            }
        }
        let now = self.now();
        let mut removed = Vec::new();
        let mut list = share["associations"].take();
        for a in list.as_array_mut().into_iter().flatten() {
            if entities.contains(&text(&a["associatedEntity"])) {
                a["status"] = json!("DISASSOCIATED");
                a["lastUpdatedTime"] = json!(now);
                removed.push(a.clone());
            }
        }
        share["associations"] = list;
        for a in &removed {
            if let Some(to) = principal_account(text(&a["associatedEntity"])) {
                self.expire(ctx, &share, Some(to))?;
            }
        }
        self.save_share(ctx, &mut share)?;
        let removed: Vec<Value> = removed.iter().map(|a| association(&share, a)).collect();
        Ok(json!({ "resourceShareAssociations": removed }))
    }

    /// The shares `resourceOwner` selects.
    fn visible(&self, ctx: &RequestContext, owner: &Value) -> Result<Vec<Value>, CloudError> {
        let (account, _) = location(ctx);
        let mut all = self.all(ctx, "share");
        match text(owner) {
            "SELF" => all.retain(|s| s["view"]["owningAccountId"] == account.as_str()),
            "OTHER-ACCOUNTS" => all.retain(|s| shared_with(s, &account)),
            _ => return Err(invalid("resourceOwner is SELF or OTHER-ACCOUNTS")),
        }
        Ok(all)
    }

    fn list_shares(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let mut shares = self.visible(ctx, &b["resourceOwner"])?;
        if !b["permissionVersion"].is_null() && b["permissionVersion"] != 1 {
            shares.clear();
        }
        let arns = strings(&b["resourceShareArns"]);
        shares.retain(|s| {
            let v = &s["view"];
            (arns.is_empty() || arns.contains(&text(&v["resourceShareArn"])))
                && (b["resourceShareStatus"].is_null() || v["status"] == b["resourceShareStatus"])
                && (b["name"].is_null() || v["name"] == b["name"])
                && (b["permissionArn"].is_null()
                    || strings(&s["permissions"]).contains(&text(&b["permissionArn"])))
                && b["tagFilters"].as_array().into_iter().flatten().all(|f| {
                    let values = strings(&f["tagValues"]);
                    s["tags"]
                        .get(text(&f["tagKey"]))
                        .is_some_and(|v| values.is_empty() || values.contains(&text(v)))
                })
        });
        let items = shares
            .iter()
            .map(|s| (text(&s["view"]["resourceShareArn"]).to_string(), view(s)))
            .collect();
        listing(b, "resourceShares", items)
    }

    fn list_associations(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let kind = text(&b["associationType"]);
        let (filter, other) = match kind {
            PRINCIPAL => ("principal", "resourceArn"),
            RESOURCE => ("resourceArn", "principal"),
            _ => return Err(invalid("associationType is PRINCIPAL or RESOURCE")),
        };
        if !b[other].is_null() {
            return Err(invalid(format!("{other} does not go with {kind}")));
        }
        let arns = strings(&b["resourceShareArns"]);
        let mut items = Vec::new();
        for s in self.visible(ctx, &json!("SELF"))? {
            let arn = text(&s["view"]["resourceShareArn"]);
            if !arns.is_empty() && !arns.contains(&arn) {
                continue;
            }
            for a in s["associations"].as_array().into_iter().flatten() {
                let wanted = a["associationType"] == kind
                    && (b[filter].is_null() || a["associatedEntity"] == b[filter])
                    && (b["associationStatus"].is_null() || a["status"] == b["associationStatus"]);
                if wanted {
                    let key = format!("{arn}|{}", text(&a["associatedEntity"]));
                    items.push((key, association(&s, a)));
                }
            }
        }
        listing(b, "resourceShareAssociations", items)
    }

    fn list_invitations(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let (account, _) = location(ctx);
        let arns = strings(&b["resourceShareInvitationArns"]);
        let shares = strings(&b["resourceShareArns"]);
        let items = self
            .all(ctx, "invitation")
            .into_iter()
            .filter(|i| {
                i["receiverAccountId"] == account.as_str()
                    && (arns.is_empty() || arns.contains(&text(&i["resourceShareInvitationArn"])))
                    && (shares.is_empty() || shares.contains(&text(&i["resourceShareArn"])))
            })
            .map(|i| (text(&i["resourceShareInvitationArn"]).to_string(), i))
            .collect();
        listing(b, "resourceShareInvitations", items)
    }

    fn answer(&self, ctx: &RequestContext, b: &Value, status: &str) -> Result<Value, CloudError> {
        let (account, _) = location(ctx);
        let arn = text(&b["resourceShareInvitationArn"]);
        let mut invitation = self
            .get(ctx, "invitation", id_of(arn))
            .filter(|i| {
                i["resourceShareInvitationArn"] == arn && i["receiverAccountId"] == account.as_str()
            })
            .ok_or_else(|| {
                error(
                    "ResourceShareInvitationArnNotFoundException",
                    format!("{arn} was not found"),
                )
            })?;
        let refused = match text(&invitation["status"]) {
            "ACCEPTED" => Some("ResourceShareInvitationAlreadyAcceptedException"),
            "REJECTED" => Some("ResourceShareInvitationAlreadyRejectedException"),
            "EXPIRED" => Some("ResourceShareInvitationExpiredException"),
            _ => None,
        };
        if let Some(code) = refused {
            return Err(error(code, "the invitation is no longer pending"));
        }
        invitation["status"] = json!(status);
        self.put(ctx, "invitation", id_of(arn), &invitation)?;
        let share_id = id_of(text(&invitation["resourceShareArn"])).to_string();
        if let Some(mut share) = self.get(ctx, "share", &share_id) {
            let next = match status {
                "ACCEPTED" => "ASSOCIATED",
                _ => "DISASSOCIATED",
            };
            for a in share["associations"].as_array_mut().into_iter().flatten() {
                let theirs = a["status"] == "ASSOCIATING"
                    && principal_account(text(&a["associatedEntity"])) == Some(&account);
                if theirs {
                    a["status"] = json!(next);
                }
            }
            self.save_share(ctx, &mut share)?;
        }
        Ok(json!({ "resourceShareInvitation": invitation }))
    }

    fn list_resources(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let shares = strings(&b["resourceShareArns"]);
        let resources = strings(&b["resourceArns"]);
        let principal = text(&b["principal"]);
        let mut items = Vec::new();
        for s in self.visible(ctx, &b["resourceOwner"])? {
            let arn = text(&s["view"]["resourceShareArn"]);
            let wanted = (shares.is_empty() || shares.contains(&arn))
                && s["view"]["status"] == "ACTIVE"
                // `principal` is the other party: whom SELF shares with, or who shares.
                && (principal.is_empty()
                    || match text(&b["resourceOwner"]) {
                        "SELF" => live(&s, PRINCIPAL)
                            .any(|a| a["associatedEntity"] == principal),
                        _ => s["view"]["owningAccountId"] == principal,
                    });
            if !wanted {
                continue;
            }
            for a in live(&s, RESOURCE) {
                let resource = text(&a["associatedEntity"]);
                let kind = resource_type(resource);
                let chosen = (resources.is_empty() || resources.contains(&resource))
                    && (b["resourceType"].is_null()
                        || text(&b["resourceType"]).eq_ignore_ascii_case(&kind));
                if chosen {
                    let item = json!({
                        "arn": resource, "type": kind, "resourceShareArn": arn,
                        "status": "AVAILABLE", "resourceRegionScope": "REGIONAL",
                        "creationTime": a["creationTime"],
                        "lastUpdatedTime": a["lastUpdatedTime"],
                    });
                    items.push((format!("{arn}|{resource}"), item));
                }
            }
        }
        listing(b, "resources", items)
    }

    fn list_types(&self, b: &Value) -> Result<Value, CloudError> {
        let items = [
            "ec2:Subnet",
            "ec2:TransitGateway",
            "ec2:PrefixList",
            "resource-groups:Group",
            "route53resolver:FirewallRuleGroup",
            "route53resolver:ResolverQueryLogConfig",
            "route53resolver:ResolverRule",
        ]
        .into_iter()
        .map(|kind| {
            let service = kind.split(':').next().unwrap_or_default();
            let item = json!({
                "resourceType": kind, "serviceName": service,
                "resourceRegionScope": "REGIONAL",
            });
            (kind.to_string(), item)
        })
        .collect();
        listing(b, "resourceTypes", items)
    }

    /// Records a share's tags; used by the tagging operations.
    pub(crate) fn retag_share(
        &self,
        ctx: &RequestContext,
        arn: &Value,
        change: impl FnOnce(&mut Value) -> Result<(), CloudError>,
    ) -> Result<(), CloudError> {
        let mut share = self.own_share(ctx, arn)?;
        change(&mut share["tags"])?;
        self.save_share(ctx, &mut share)
    }

    /// The shares that use a permission.
    pub(crate) fn uses_of(&self, ctx: &RequestContext, permission: &str) -> usize {
        self.all(ctx, "share")
            .iter()
            .filter(|s| {
                s["view"]["status"] != "DELETED" && strings(&s["permissions"]).contains(&permission)
            })
            .count()
    }

    pub(crate) fn share_permissions(
        &self,
        ctx: &RequestContext,
        arn: &Value,
    ) -> Result<Vec<String>, CloudError> {
        let share = self.own_share(ctx, arn)?;
        Ok(strings(&share["permissions"])
            .into_iter()
            .map(String::from)
            .collect())
    }
}
