//! Cluster settings and capacity providers, task definition families and deletion, and tags on
//! the three kinds of ECS resource.

use crate::{client_error, family_of, gen, scope, view, Ecs};
use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{Body, CloudError, OpInput, OpMeta, OpOutput, RequestContext};
use serde_json::{json, Value};

const PROVIDER: &str = "capacity_provider";
const BUILTIN: [&str; 2] = ["FARGATE", "FARGATE_SPOT"];

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg.into()).with_code("InvalidParameterException")
}

fn short(reference: &str) -> &str {
    reference.rsplit('/').next().unwrap_or(reference)
}

fn list_of(v: &Value) -> Vec<Value> {
    v.as_array().cloned().unwrap_or_default()
}

/// A page of `items` under `field`, `maxResults` at a time.
fn page(items: Vec<Value>, field: &str, input: &Value) -> Result<OpOutput, CloudError> {
    let start = match input["nextToken"].as_str() {
        Some(t) => t.parse().map_err(|_| invalid("Invalid token."))?,
        None => 0usize,
    };
    let max = input["maxResults"].as_u64().unwrap_or(100).clamp(1, 100) as usize;
    let mut out = json!({ field: items.iter().skip(start).take(max).collect::<Vec<_>>() });
    if start + max < items.len() {
        out["nextToken"] = json!((start + max).to_string());
    }
    Ok(OpOutput::json(out))
}

fn check_tags(tags: &[Value]) -> Result<(), CloudError> {
    if tags.len() > 50 {
        return Err(invalid("A resource can have at most 50 tags."));
    }
    let bad = |t: &Value| {
        t["key"]
            .as_str()
            .is_none_or(|k| k.is_empty() || k.len() > 128 || k.starts_with("aws:"))
    };
    if tags.iter().any(bad) {
        return Err(invalid("Invalid tag key."));
    }
    Ok(())
}

fn merged(mut current: Vec<Value>, add: &[Value], remove: &[Value]) -> Vec<Value> {
    current.retain(|t| !remove.contains(&t["key"]));
    for t in add {
        match current.iter_mut().find(|c| c["key"] == t["key"]) {
            Some(slot) => *slot = t.clone(),
            None => current.push(t.clone()),
        }
    }
    current
}

impl Ecs {
    /// Every cluster, as `DescribeClusters` shows it.
    pub(crate) async fn clusters(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Vec<Value>, CloudError> {
        let describe = gen::OPS
            .iter()
            .find(|m| m.name == "DescribeClusters")
            .ok_or_else(|| CloudError::internal("DescribeClusters missing"))?;
        let mut probe = input.clone();
        probe.body = json!({});
        Ok(match self.generic.serve(ctx, describe, probe).await?.body {
            Body::Json(v) => list_of(&v["clusters"]),
            _ => vec![],
        })
    }

    async fn cluster_named(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        reference: &str,
    ) -> Result<Value, CloudError> {
        self.clusters(ctx, input)
            .await?
            .into_iter()
            .find(|c| c["clusterName"] == short(reference))
            .ok_or_else(|| {
                CloudError::not_found("Cluster not found.").with_code("ClusterNotFoundException")
            })
    }

    pub(crate) async fn list_clusters(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let arns = self
            .clusters(ctx, input)
            .await?
            .into_iter()
            .map(|c| c["clusterArn"].clone())
            .collect();
        page(arns, "clusterArns", &input.body)
    }

    /// Settings of the caller (`PutAccountSetting`) override the account's defaults.
    pub(crate) fn account_settings(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        const NS: &str = "ecs-account-settings";
        const NAMES: [&str; 10] = [
            "serviceLongArnFormat",
            "taskLongArnFormat",
            "containerInstanceLongArnFormat",
            "awsvpcTrunking",
            "containerInsights",
            "fargateFIPSMode",
            "tagResourceAuthorization",
            "fargateTaskRetirementWaitPeriod",
            "guardDutyActivate",
            "defaultLogDriverMode",
        ];
        let body = &input.body;
        let (account, region) = crate::scope(ctx);
        let prefix = format!("{account}/{region}/");
        let name = body["name"].as_str().unwrap_or_default();
        let principal = match (op, body["principalArn"].as_str()) {
            ("PutAccountSettingDefault", _) => format!("arn:aws:iam::{account}:root"),
            (_, Some(p)) => p.to_string(),
            _ => ctx.principal.id.clone(),
        };
        if op == "ListAccountSettings" {
            let value = body["value"].as_str();
            let wanted = body["principalArn"].as_str();
            let found: Vec<Value> = self
                .host
                .state
                .list(NS, &ctx.sandbox, &prefix)
                .into_iter()
                .map(|(_, v)| v)
                .filter(|v| name.is_empty() || v["name"] == name)
                .filter(|v| value.is_none_or(|x| v["value"] == x))
                .filter(|v| wanted.is_none_or(|x| v["principalArn"] == x))
                .collect();
            return Ok(OpOutput::json(json!({ "settings": found })));
        }
        if !NAMES.contains(&name) {
            return Err(invalid(format!("Invalid account setting name: {name}")));
        }
        let key = format!("{prefix}{principal}/{name}");
        let setting = if op == "DeleteAccountSetting" {
            self.host
                .state
                .delete(NS, &ctx.sandbox, &key)
                .ok_or_else(|| invalid("The account setting is not set for this principal"))?
        } else {
            let value = body["value"]
                .as_str()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| invalid("value is required"))?;
            let setting =
                json!({"name": name, "value": value, "principalArn": principal, "type": "user"});
            self.host.state.put(NS, &ctx.sandbox, &key, setting.clone());
            setting
        };
        Ok(OpOutput::json(json!({ "setting": setting })))
    }

    pub(crate) fn list_families(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let prefix = input.body["familyPrefix"].as_str().unwrap_or_default();
        let status = input.body["status"].as_str().unwrap_or("ALL");
        let definitions = self.definitions(ctx);
        let active: Vec<&str> = definitions
            .iter()
            .filter(|r| r.body["status"] == "ACTIVE")
            .map(family_of)
            .collect();
        let mut families: Vec<&str> = definitions
            .iter()
            .filter(|r| r.body["status"] != "DELETE_IN_PROGRESS")
            .map(family_of)
            .filter(|f| f.starts_with(prefix))
            .filter(|f| match status {
                "ACTIVE" => active.contains(f),
                "INACTIVE" => !active.contains(f),
                _ => true,
            })
            .collect();
        families.sort_unstable();
        families.dedup();
        page(
            families.into_iter().map(Value::from).collect(),
            "families",
            &input.body,
        )
    }

    /// Only inactive revisions can be deleted; each answers for itself.
    pub(crate) fn delete_definitions(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let wanted = list_of(&input.body["taskDefinitions"]);
        if wanted.is_empty() || wanted.len() > 10 {
            return Err(invalid("Specify between 1 and 10 task definitions."));
        }
        let (mut done, mut failures) = (Vec::new(), Vec::new());
        for reference in wanted.iter().filter_map(Value::as_str) {
            let revision = reference.rsplit_once(':').is_some();
            match self.resolve(ctx, reference) {
                Ok(rec) if revision && rec.body["status"] == "INACTIVE" => {
                    let mut body = rec.body.clone();
                    body["status"] = json!("DELETE_IN_PROGRESS");
                    body["deleteRequestedAt"] = self.epoch();
                    let rec = CrudEngine::new(&self.host).replace(&ctx.sandbox, rec, body)?;
                    done.push(view(&rec)["taskDefinition"].clone());
                }
                _ => failures.push(json!({"arn": reference,
                    "reason": "The specified task definition is not an INACTIVE revision."})),
            }
        }
        Ok(OpOutput::json(
            json!({"taskDefinitions": done, "failures": failures}),
        ))
    }

    fn provider_key(ctx: &RequestContext, name: &str) -> String {
        let (account, region) = scope(ctx);
        format!("{account}/{region}/{name}")
    }

    fn provider(&self, ctx: &RequestContext, reference: &str) -> Option<Value> {
        let name = short(reference);
        if BUILTIN.contains(&name) {
            let (account, region) = scope(ctx);
            return Some(json!({"name": name, "status": "ACTIVE", "tags": [],
                "capacityProviderArn":
                    format!("arn:aws:ecs:{region}:{account}:capacity-provider/{name}")}));
        }
        CrudEngine::new(&self.host)
            .get(&ctx.sandbox, PROVIDER, &Self::provider_key(ctx, name))
            .map(|r| r.body)
    }

    pub(crate) fn create_provider(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let name = b["name"].as_str().unwrap_or_default();
        let lower = name.to_ascii_lowercase();
        let reserved = ["aws", "ecs", "fargate"]
            .iter()
            .any(|p| lower.starts_with(p));
        let legal = name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if name.is_empty() || name.len() > 255 || reserved || !legal {
            return Err(invalid(format!(
                "The capacity provider name '{name}' is not valid."
            )));
        }
        if !b["managedInstancesProvider"].is_null() {
            return Err(invalid(
                "MCLE supports Auto Scaling group capacity providers only.",
            ));
        }
        let mut group = b["autoScalingGroupProvider"].clone();
        if group["autoScalingGroupArn"]
            .as_str()
            .unwrap_or_default()
            .is_empty()
        {
            return Err(invalid("autoScalingGroupProvider is required."));
        }
        for (k, v) in [
            ("managedTerminationProtection", "DISABLED"),
            ("managedDraining", "ENABLED"),
        ] {
            if group[k].is_null() {
                group[k] = json!(v);
            }
        }
        let tags = list_of(&b["tags"]);
        check_tags(&tags)?;
        let (account, region) = scope(ctx);
        let body = json!({"name": name, "status": "ACTIVE", "autoScalingGroupProvider": group,
            "capacityProviderArn":
                format!("arn:aws:ecs:{region}:{account}:capacity-provider/{name}"),
            "tags": tags});
        let target = CrudTarget {
            id: Self::provider_key(ctx, name),
            name: name.to_string(),
            parent: format!("{account}/{region}"),
        };
        CrudEngine::new(&self.host)
            .create(&ctx.sandbox, PROVIDER, &target, body.clone())?
            .ok_or_else(|| client_error("The specified capacity provider already exists."))?;
        Ok(OpOutput::json(json!({"capacityProvider": body})))
    }

    pub(crate) fn describe_providers(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let named = list_of(&input.body["capacityProviders"]);
        let with_tags = list_of(&input.body["include"]).contains(&json!("TAGS"));
        let (account, region) = scope(ctx);
        let (mut found, mut failures) = (Vec::new(), Vec::new());
        if named.is_empty() {
            found.extend(BUILTIN.iter().filter_map(|n| self.provider(ctx, n)));
            found.extend(
                CrudEngine::new(&self.host)
                    .list(&ctx.sandbox, PROVIDER, &format!("{account}/{region}"))
                    .into_iter()
                    .map(|r| r.body),
            );
        }
        for n in named.iter().filter_map(Value::as_str) {
            match self.provider(ctx, n) {
                Some(p) => found.push(p),
                None => failures.push(json!({"arn": n, "reason": "MISSING"})),
            }
        }
        if !with_tags {
            for p in &mut found {
                if let Some(o) = p.as_object_mut() {
                    o.remove("tags");
                }
            }
        }
        let max = input.body["maxResults"].as_u64().unwrap_or(10).clamp(1, 10);
        let mut body = input.body.clone();
        body["maxResults"] = json!(max);
        let mut out = page(found, "capacityProviders", &body)?;
        if let Body::Json(v) = &mut out.body {
            v["failures"] = Value::Array(failures);
        }
        Ok(out)
    }

    fn own_provider(
        &self,
        ctx: &RequestContext,
        reference: &str,
    ) -> Result<mcle_sdk::crud::CrudRecord, CloudError> {
        let name = short(reference);
        if BUILTIN.contains(&name) {
            return Err(invalid(format!(
                "The {name} capacity provider cannot be changed."
            )));
        }
        CrudEngine::new(&self.host)
            .get(&ctx.sandbox, PROVIDER, &Self::provider_key(ctx, name))
            .ok_or_else(|| client_error("The specified capacity provider does not exist."))
    }

    pub(crate) fn update_provider(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let rec = self.own_provider(ctx, input.body["name"].as_str().unwrap_or_default())?;
        let mut body = rec.body.clone();
        if let Some(changes) = input.body["autoScalingGroupProvider"].as_object() {
            for (k, v) in changes {
                if k == "autoScalingGroupArn" {
                    return Err(invalid("The Auto Scaling group cannot be changed."));
                }
                body["autoScalingGroupProvider"][k] = v.clone();
            }
        }
        body["updateStatus"] = json!("UPDATE_COMPLETE");
        CrudEngine::new(&self.host).replace(&ctx.sandbox, rec, body.clone())?;
        Ok(OpOutput::json(json!({"capacityProvider": body})))
    }

    pub(crate) async fn delete_provider(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let rec = self.own_provider(
            ctx,
            input.body["capacityProvider"].as_str().unwrap_or_default(),
        )?;
        let name = rec.name.clone();
        let used = self
            .clusters(ctx, input)
            .await?
            .iter()
            .any(|c| list_of(&c["capacityProviders"]).contains(&json!(name)));
        if used {
            return Err(client_error(
                "The capacity provider is associated with a cluster and cannot be deleted.",
            ));
        }
        CrudEngine::new(&self.host).delete(&ctx.sandbox, PROVIDER, &rec.id);
        let mut body = rec.body;
        body["status"] = json!("INACTIVE");
        body["updateStatus"] = json!("DELETE_COMPLETE");
        Ok(OpOutput::json(json!({"capacityProvider": body})))
    }

    /// `UpdateCluster`, `UpdateClusterSettings` and `PutClusterCapacityProviders` change the
    /// stored cluster once what they ask for is allowed.
    pub(crate) async fn update_cluster(
        &self,
        ctx: &RequestContext,
        meta: &OpMeta,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let cluster = input.body["cluster"].as_str().unwrap_or_default();
        self.cluster_named(ctx, &input, cluster).await?;
        for s in list_of(&input.body["settings"]) {
            let value = s["value"].as_str().unwrap_or_default();
            if s["name"] != "containerInsights"
                || !["enabled", "disabled", "enhanced"].contains(&value)
            {
                return Err(invalid("Invalid cluster setting."));
            }
        }
        if meta.name == "PutClusterCapacityProviders" {
            let (Some(providers), Some(strategy)) = (
                input.body["capacityProviders"].as_array(),
                input.body["defaultCapacityProviderStrategy"].as_array(),
            ) else {
                return Err(invalid(
                    "capacityProviders and defaultCapacityProviderStrategy are required.",
                ));
            };
            for p in providers.iter().filter_map(Value::as_str) {
                if self.provider(ctx, p).is_none() {
                    return Err(client_error(format!(
                        "The capacity provider {p} does not exist."
                    )));
                }
            }
            if strategy
                .iter()
                .any(|s| !providers.contains(&s["capacityProvider"]))
            {
                return Err(invalid(
                    "The default strategy may only name providers of the cluster.",
                ));
            }
        }
        self.generic.serve(ctx, meta, input).await
    }

    /// `ListTagsForResource`, `TagResource` and `UntagResource` for clusters, task
    /// definitions, services and capacity providers.
    pub(crate) async fn tags(
        &self,
        ctx: &RequestContext,
        meta: &OpMeta,
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let arn = input.body["resourceArn"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let add = list_of(&input.body["tags"]);
        let remove = list_of(&input.body["tagKeys"]);
        let write = meta.name != "ListTagsForResource";
        check_tags(&add)?;
        let answer = |tags: Vec<Value>| {
            OpOutput::json(if write {
                json!({})
            } else {
                json!({ "tags": tags })
            })
        };
        if arn.contains(":task-definition/") {
            let rec = self.resolve(ctx, &arn)?;
            let mut body = rec.body.clone();
            let tags = merged(list_of(&body["_tags"]), &add, &remove);
            check_tags(&tags)?;
            if write {
                body["_tags"] = json!(tags);
                CrudEngine::new(&self.host).replace(&ctx.sandbox, rec, body)?;
            }
            return Ok(answer(tags));
        }
        if arn.contains(":service/") {
            let mut tags = Vec::new();
            self.edit_service(ctx, &arn, |record| {
                tags = merged(list_of(&record["tags"]), &add, &remove);
                check_tags(&tags)?;
                if write {
                    record["tags"] = json!(tags);
                }
                Ok(())
            })?;
            return Ok(answer(tags));
        }
        if arn.contains(":capacity-provider/") {
            let rec = self.own_provider(ctx, &arn)?;
            let mut body = rec.body.clone();
            let tags = merged(list_of(&body["tags"]), &add, &remove);
            check_tags(&tags)?;
            if write {
                body["tags"] = json!(tags);
                CrudEngine::new(&self.host).replace(&ctx.sandbox, rec, body)?;
            }
            return Ok(answer(tags));
        }
        let cluster = self.cluster_named(ctx, &input, &arn).await?;
        if cluster["clusterArn"] != arn.as_str() {
            return Err(
                CloudError::not_found("Cluster not found.").with_code("ClusterNotFoundException")
            );
        }
        let find = |name: &str| {
            let meta = gen::OPS
                .iter()
                .find(|m| m.name == name)
                .ok_or_else(|| CloudError::internal("tagging operation missing"))?;
            // The generic handler picks its behaviour by the name of the operation.
            let mut ctx = ctx.clone();
            ctx.op = name.into();
            Ok::<_, CloudError>((ctx, meta))
        };
        let mut probe = input.clone();
        probe.body = json!({"resourceArn": arn});
        let (list_ctx, list) = find("ListTagsForResource")?;
        let current = match self.generic.serve(&list_ctx, list, probe).await?.body {
            Body::Json(v) => list_of(&v["tags"]),
            _ => vec![],
        };
        let tags = merged(current, &add, &remove);
        check_tags(&tags)?;
        if write {
            input.body = json!({"resourceArn": arn, "tags": tags});
            let (write_ctx, tag) = find("TagResource")?;
            self.generic.serve(&write_ctx, tag, input).await?;
        }
        Ok(answer(tags))
    }
}
