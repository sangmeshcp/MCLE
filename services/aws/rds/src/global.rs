//! Global clusters and event notification subscriptions.

use crate::extras::page;
use crate::more::untagged;
use crate::*;
use mcle_engine_pubsub::relay;
use mcle_sdk::crud::CrudTarget;

const GLOBAL: &str = "db-global-cluster";
pub(crate) const SUBSCRIPTION: Kind = Kind {
    ty: "db-event-subscription",
    id_field: "CustSubscriptionId",
    arn_field: "EventSubscriptionArn",
    arn_segment: "es",
    not_found: "SubscriptionNotFound",
    exists: "SubscriptionAlreadyExist",
};

/// The event categories each source type can be subscribed to.
const CATEGORIES: &[(&str, &[&str])] = &[
    (
        "db-instance",
        &[
            "availability",
            "backup",
            "configuration change",
            "creation",
            "deletion",
            "failover",
            "failure",
            "low storage",
            "maintenance",
            "notification",
            "read replica",
            "recovery",
            "restoration",
        ],
    ),
    (
        "db-cluster",
        &[
            "creation",
            "deletion",
            "failover",
            "failure",
            "global failover",
            "maintenance",
            "notification",
            "configuration change",
        ],
    ),
    ("db-parameter-group", &["configuration change"]),
    ("db-security-group", &["configuration change", "failure"]),
    (
        "db-snapshot",
        &["creation", "deletion", "notification", "restoration"],
    ),
    ("db-cluster-snapshot", &["backup", "notification"]),
    (
        "db-proxy",
        &["configuration change", "creation", "deletion"],
    ),
];

fn global_key(ctx: &RequestContext, id: &str) -> String {
    format!("{}/{}", account_region(ctx).0, id.to_ascii_lowercase())
}

/// A request context for the region of a cluster ARN in the caller's account.
fn in_region(ctx: &RequestContext, arn: &str) -> Option<(RequestContext, String)> {
    let p: Vec<&str> = arn.split(':').collect();
    let (account, _) = account_region(ctx);
    if p.len() != 7 || p[2] != "rds" || p[5] != "cluster" || p[4] != account {
        return None;
    }
    let mut there = ctx.clone();
    there.scope = Scope::Aws {
        account,
        region: p[3].to_string(),
    };
    Some((there, p[6].to_string()))
}

impl Rds {
    fn global(&self, ctx: &RequestContext, id: &str) -> Result<CrudRecord, CloudError> {
        self.engine
            .get(&ctx.sandbox, GLOBAL, &global_key(ctx, id))
            .ok_or_else(|| {
                fault(
                    "GlobalClusterNotFoundFault",
                    404,
                    format!("Global cluster {id} not found."),
                )
            })
    }

    pub(crate) fn globals(&self, ctx: &RequestContext) -> Vec<CrudRecord> {
        let mut recs = self
            .engine
            .list(&ctx.sandbox, GLOBAL, &account_region(ctx).0);
        recs.sort_by_key(|r| r.created);
        recs
    }

    fn global_by_member(&self, ctx: &RequestContext, arn: &str) -> Option<CrudRecord> {
        self.globals(ctx).into_iter().find(|g| {
            items(g.body.get("GlobalClusterMembers"))
                .iter()
                .any(|m| m["DBClusterArn"] == arn)
        })
    }

    pub(crate) fn in_global_cluster(&self, ctx: &RequestContext, arn: &str) -> bool {
        self.global_by_member(ctx, arn).is_some()
    }

    fn set_cluster_global(&self, ctx: &RequestContext, arn: &str, global: Option<&str>) {
        let Some((there, id)) = in_region(ctx, arn) else {
            return;
        };
        let Some(rec) = self.get(&there, CLUSTER, &id) else {
            return;
        };
        let mut body = rec.body.clone();
        match global {
            Some(g) => body["GlobalClusterIdentifier"] = json!(g),
            None => {
                if let Some(o) = body.as_object_mut() {
                    o.remove("GlobalClusterIdentifier");
                }
            }
        }
        if let Err(e) = self.engine.replace(&there.sandbox, rec, body) {
            tracing::warn!("RDS cluster not updated: {e}");
        }
    }

    /// Checks that a cluster being created may join the global cluster it names.
    pub(crate) fn may_join(
        &self,
        ctx: &RequestContext,
        global: &str,
        engine: &str,
    ) -> Result<(), CloudError> {
        let g = self.global(ctx, global)?.body;
        if g["Engine"] != engine {
            return Err(combination(format!(
                "The global cluster's engine is {}.",
                str_of(&g, "Engine")
            )));
        }
        let (_, region) = account_region(ctx);
        let here = format!(":{region}:");
        if items(g.get("GlobalClusterMembers"))
            .iter()
            .any(|m| str_of(m, "DBClusterArn").contains(&here))
        {
            return Err(fault(
                "InvalidGlobalClusterStateFault",
                400,
                "The global cluster already has a cluster in this region.",
            ));
        }
        Ok(())
    }

    /// Adds a new cluster; the first member is the writer.
    pub(crate) fn join(
        &self,
        ctx: &RequestContext,
        global: &str,
        arn: &str,
    ) -> Result<(), CloudError> {
        let rec = self.global(ctx, global)?;
        let mut body = rec.body.clone();
        let mut members = items(body.get("GlobalClusterMembers"));
        let writer = members.is_empty();
        members.push(json!({"DBClusterArn": arn, "IsWriter": writer, "Readers": []}));
        body["GlobalClusterMembers"] = json!(members);
        self.engine.replace(&ctx.sandbox, rec, body)?;
        Ok(())
    }

    fn global_view(mut v: Value) -> Value {
        let members: Vec<Value> = items(v.get("GlobalClusterMembers"));
        let readers: Vec<Value> = members
            .iter()
            .filter(|m| m["IsWriter"] != true)
            .map(|m| m["DBClusterArn"].clone())
            .collect();
        let members: Vec<Value> = members
            .into_iter()
            .map(|mut m| {
                if m["IsWriter"] == true {
                    m["Readers"] = json!(readers);
                } else {
                    m["SynchronizationStatus"] = json!("connected");
                }
                m
            })
            .collect();
        v["GlobalClusterMembers"] = json!(members);
        public(v)
    }

    pub(crate) fn global_clusters(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let id = str_of(b, "GlobalClusterIdentifier");
        let lower = id.to_ascii_lowercase();
        let wrap = |v: Value| json!({ "GlobalCluster": Self::global_view(v) });
        match op {
            "CreateGlobalCluster" => {
                if self
                    .engine
                    .get(&ctx.sandbox, GLOBAL, &global_key(ctx, id))
                    .is_some()
                {
                    return Err(fault(
                        "GlobalClusterAlreadyExistsFault",
                        400,
                        format!("Global cluster {id} already exists."),
                    ));
                }
                let source = match opt_str(b, "SourceDBClusterIdentifier") {
                    Some(s) => {
                        let (there, name) = in_region(ctx, s)
                            .unwrap_or_else(|| (ctx.clone(), s.to_ascii_lowercase()));
                        let c = self.find(&there, CLUSTER, &name)?.body;
                        if self.in_global_cluster(ctx, str_of(&c, "DBClusterArn")) {
                            return Err(fault(
                                "InvalidDBClusterStateFault",
                                400,
                                "The cluster already belongs to a global cluster.",
                            ));
                        }
                        let conflicts = ["Engine", "EngineVersion", "DatabaseName"]
                            .iter()
                            .any(|k| opt_str(b, k).is_some())
                            || bool_of(b, "StorageEncrypted").is_some();
                        if conflicts {
                            return Err(combination(
                                "A global cluster made from a source cluster takes its settings.",
                            ));
                        }
                        Some(c)
                    }
                    None => None,
                };
                let of = |k: &str| {
                    source
                        .as_ref()
                        .map(|c| c[k].clone())
                        .unwrap_or_else(|| b[k].clone())
                };
                let engine = match of("Engine") {
                    Value::Null => json!("aurora"),
                    e => e,
                };
                let engine_name = engine.as_str().unwrap_or_default();
                if !engine_name.starts_with("aurora") {
                    return Err(invalid("A global cluster needs an Aurora engine."));
                }
                let version = of("EngineVersion");
                let (account, _) = account_region(ctx);
                let mut body = json!({
                    "GlobalClusterIdentifier": lower,
                    "GlobalClusterResourceId": format!("cluster-{}", self.host.ids.alnum(16).to_ascii_lowercase()),
                    "GlobalClusterArn": format!("arn:aws:rds::{account}:global-cluster:{lower}"),
                    "Status": "available",
                    "Engine": engine_name,
                    "EngineVersion": engine_info(engine_name, version.as_str()).version,
                    "StorageEncrypted": of("StorageEncrypted").as_bool()
                        .or_else(|| bool_of(b, "StorageEncrypted")).unwrap_or(false),
                    "DeletionProtection": bool_of(b, "DeletionProtection").unwrap_or(false),
                    "GlobalClusterMembers": [],
                    "TagList": items(b.get("Tags")),
                    "Endpoint": format!("{lower}.global-{}.global.rds.amazonaws.com", self.suffix()),
                });
                let database = of("DatabaseName");
                if !database.is_null() {
                    body["DatabaseName"] = database;
                }
                let target = CrudTarget {
                    id: global_key(ctx, id),
                    name: lower.clone(),
                    parent: account,
                };
                self.engine
                    .create(&ctx.sandbox, GLOBAL, &target, body.clone())?;
                if let Some(c) = source {
                    let arn = str_of(&c, "DBClusterArn");
                    self.join(ctx, id, arn)?;
                    self.set_cluster_global(ctx, arn, Some(&lower));
                    body = self.global(ctx, id)?.body;
                }
                Ok(wrap(body))
            }
            "ModifyGlobalCluster" => {
                let rec = self.global(ctx, id)?;
                let mut body = rec.body.clone();
                if let Some(p) = bool_of(b, "DeletionProtection") {
                    body["DeletionProtection"] = json!(p);
                }
                if let Some(v) = opt_str(b, "EngineVersion") {
                    let major = |s: &str| s.split('.').next().unwrap_or_default().to_string();
                    if major(v) != major(str_of(&body, "EngineVersion"))
                        && bool_of(b, "AllowMajorVersionUpgrade") != Some(true)
                    {
                        return Err(combination(
                            "AllowMajorVersionUpgrade is required to change the major version.",
                        ));
                    }
                    body["EngineVersion"] = json!(v);
                }
                let Some(new) = opt_str(b, "NewGlobalClusterIdentifier") else {
                    return Ok(wrap(self.engine.replace(&ctx.sandbox, rec, body)?.body));
                };
                let new = new.to_ascii_lowercase();
                if self
                    .engine
                    .get(&ctx.sandbox, GLOBAL, &global_key(ctx, &new))
                    .is_some()
                {
                    return Err(fault(
                        "GlobalClusterAlreadyExistsFault",
                        400,
                        format!("Global cluster {new} already exists."),
                    ));
                }
                let (account, _) = account_region(ctx);
                body["GlobalClusterIdentifier"] = json!(new);
                body["GlobalClusterArn"] =
                    json!(format!("arn:aws:rds::{account}:global-cluster:{new}"));
                let target = CrudTarget {
                    id: global_key(ctx, &new),
                    name: new.clone(),
                    parent: account,
                };
                self.engine
                    .create(&ctx.sandbox, GLOBAL, &target, body.clone())?;
                self.engine.delete(&ctx.sandbox, GLOBAL, &rec.id);
                for m in items(body.get("GlobalClusterMembers")) {
                    self.set_cluster_global(ctx, str_of(&m, "DBClusterArn"), Some(&new));
                }
                Ok(wrap(body))
            }
            "RemoveFromGlobalCluster" => {
                let rec = self.global(ctx, id)?;
                let arn = str_of(b, "DbClusterIdentifier");
                let mut body = rec.body.clone();
                let mut members = items(body.get("GlobalClusterMembers"));
                let Some(at) = members.iter().position(|m| m["DBClusterArn"] == arn) else {
                    return Err(fault(
                        "DBClusterNotFoundFault",
                        404,
                        format!("{arn} is not a member of the global cluster."),
                    ));
                };
                if members[at]["IsWriter"] == true && members.len() > 1 {
                    return Err(fault(
                        "InvalidGlobalClusterStateFault",
                        400,
                        "Remove the secondary clusters before the primary one.",
                    ));
                }
                members.remove(at);
                body["GlobalClusterMembers"] = json!(members);
                let saved = self.engine.replace(&ctx.sandbox, rec, body)?.body;
                self.set_cluster_global(ctx, arn, None);
                Ok(wrap(saved))
            }
            "FailoverGlobalCluster" => {
                let rec = self.global(ctx, id)?;
                let target = str_of(b, "TargetDbClusterIdentifier");
                if bool_of(b, "Switchover") == Some(true)
                    && bool_of(b, "AllowDataLoss") == Some(true)
                {
                    return Err(combination(
                        "Switchover and AllowDataLoss cannot be used together.",
                    ));
                }
                let mut body = rec.body.clone();
                let mut members = items(body.get("GlobalClusterMembers"));
                let at = members.iter().position(|m| m["DBClusterArn"] == target);
                let Some(at) = at else {
                    return Err(fault(
                        "DBClusterNotFoundFault",
                        404,
                        format!("{target} is not a member of the global cluster."),
                    ));
                };
                if members[at]["IsWriter"] == true {
                    return Err(fault(
                        "InvalidDBClusterStateFault",
                        400,
                        "The target is already the primary cluster.",
                    ));
                }
                for (i, m) in members.iter_mut().enumerate() {
                    m["IsWriter"] = json!(i == at);
                }
                body["GlobalClusterMembers"] = json!(members);
                Ok(wrap(self.engine.replace(&ctx.sandbox, rec, body)?.body))
            }
            "DeleteGlobalCluster" => {
                let rec = self.global(ctx, id)?;
                if rec.body["DeletionProtection"] == true {
                    return Err(combination(
                        "Disable deletion protection before deleting the global cluster.",
                    ));
                }
                if !items(rec.body.get("GlobalClusterMembers")).is_empty() {
                    return Err(fault(
                        "InvalidGlobalClusterStateFault",
                        400,
                        "Remove the member clusters before deleting the global cluster.",
                    ));
                }
                self.engine.delete(&ctx.sandbox, GLOBAL, &rec.id);
                let mut body = rec.body;
                body["Status"] = json!("deleting");
                Ok(wrap(body))
            }
            _ => {
                let list = match opt_str(b, "GlobalClusterIdentifier") {
                    Some(id) => vec![self.global(ctx, id)?.body],
                    None => self.globals(ctx).into_iter().map(|r| r.body).collect(),
                };
                page(
                    list.into_iter().map(Self::global_view).collect(),
                    "GlobalClusters",
                    b,
                    100,
                )
            }
        }
    }

    fn check_categories(source_type: Option<&str>, wanted: &[String]) -> Result<(), CloudError> {
        if source_type.is_some_and(|t| !CATEGORIES.iter().any(|c| c.0 == t)) {
            return Err(invalid(format!(
                "Invalid source type: {}",
                source_type.unwrap_or_default()
            )));
        }
        for w in wanted {
            let known = CATEGORIES
                .iter()
                .filter(|c| source_type.is_none_or(|t| c.0 == t))
                .any(|c| c.1.contains(&w.as_str()));
            if !known {
                return Err(fault(
                    "SubscriptionCategoryNotFound",
                    404,
                    format!("Unknown event category: {w}"),
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn event_categories(&self, b: &Value) -> Result<Value, CloudError> {
        let source_type = opt_str(b, "SourceType");
        Self::check_categories(source_type, &[])?;
        let list: Vec<Value> = CATEGORIES
            .iter()
            .filter(|c| source_type.is_none_or(|t| c.0 == t))
            .map(|c| json!({"SourceType": c.0, "EventCategories": c.1}))
            .collect();
        Ok(json!({ "EventCategoriesMapList": list }))
    }

    pub(crate) fn subscriptions(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let name = str_of(b, "SubscriptionName");
        let wrap = |v: Value| json!({ "EventSubscription": untagged(public(v)) });
        match op {
            "CreateEventSubscription" => {
                let topic = str_of(b, "SnsTopicArn");
                if !topic.starts_with("arn:aws:sns:") {
                    return Err(fault(
                        "SNSInvalidTopic",
                        400,
                        format!("Invalid SNS topic ARN: {topic}"),
                    ));
                }
                let source_type = opt_str(b, "SourceType");
                let categories = strings(b.get("EventCategories"));
                Self::check_categories(source_type, &categories)?;
                let sources: Vec<String> = strings(b.get("SourceIds"))
                    .iter()
                    .map(|s| s.to_ascii_lowercase())
                    .collect();
                if !sources.is_empty() && source_type.is_none() {
                    return Err(combination("SourceType is required with SourceIds."));
                }
                let (account, _) = account_region(ctx);
                let mut body = json!({
                    "CustomerAwsId": account, "SnsTopicArn": topic, "Status": "active",
                    "SubscriptionCreationTime": self.now(),
                    "Enabled": bool_of(b, "Enabled").unwrap_or(true),
                    "SourceIdsList": sources, "EventCategoriesList": categories,
                });
                if let Some(t) = source_type {
                    body["SourceType"] = json!(t);
                }
                Ok(wrap(self.insert(ctx, SUBSCRIPTION, name, body, b)?))
            }
            "DeleteEventSubscription" => {
                let mut body = self.remove(ctx, SUBSCRIPTION, name)?;
                body["Status"] = json!("deleting");
                Ok(wrap(body))
            }
            _ => {
                let list =
                    self.describe(ctx, SUBSCRIPTION, opt_str(b, "SubscriptionName"), |_| true)?;
                page(
                    list.into_iter().map(untagged).collect(),
                    "EventSubscriptionsList",
                    b,
                    100,
                )
            }
        }
    }

    /// Publishes an event to the topic of every subscription it matches.
    pub(crate) fn notify(&self, ctx: &RequestContext, event: &Value) {
        let categories = strings(event.get("EventCategories"));
        let source = str_of(event, "SourceIdentifier");
        for s in self.all(ctx, SUBSCRIPTION) {
            let want = strings(s.body.get("EventCategoriesList"));
            let ids = strings(s.body.get("SourceIdsList"));
            if s.body["Enabled"] != true
                || opt_str(&s.body, "SourceType").is_some_and(|t| event["SourceType"] != t)
                || !(want.is_empty() || categories.iter().any(|c| want.contains(c)))
                || !(ids.is_empty() || ids.iter().any(|i| i == source))
            {
                continue;
            }
            let topic = str_of(&s.body, "SnsTopicArn");
            let p: Vec<&str> = topic.split(':').collect();
            if p.len() < 6 {
                continue;
            }
            let scope = Scope::Aws {
                account: p[4].to_string(),
                region: p[3].to_string(),
            };
            let message = json!({
                "Event Source": event["SourceType"],
                "Event Time": event["Date"],
                "Source ID": source,
                "Source ARN": event["SourceArn"],
                "Event Message": event["Message"],
            });
            relay::send(
                &self.host,
                ctx,
                &scope,
                "aws:sns:Publish",
                topic,
                json!({"TopicArn": topic, "Message": message.to_string(), "Subject": "RDS Notification Message"}),
            );
        }
    }
}
