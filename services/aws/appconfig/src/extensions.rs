//! Extensions, their associations, and the Lambda actions they run at the action points of
//! hosted versions and deployments.

use crate::{bad, err, missing, resolve, scope, tags_in, AppConfig, ENV, PROFILE};
use base64::Engine as _;
use mcle_cloud_aws::targets;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext, Store};
use serde_json::{json, Value};

const PRE_VERSION: &str = "PRE_CREATE_HOSTED_CONFIGURATION_VERSION";
const PRE_DEPLOY: &str = "PRE_START_DEPLOYMENT";
const ON_START: &str = "ON_DEPLOYMENT_START";
const ON_COMPLETE: &str = "ON_DEPLOYMENT_COMPLETE";

fn camel(point: &str) -> String {
    point
        .split('_')
        .map(|w| format!("{}{}", &w[..1], w[1..].to_ascii_lowercase()))
        .collect()
}

/// Only Lambda actions can be run; the role is needed to invoke them as AppConfig would.
fn check_actions(actions: &Value) -> Result<Vec<String>, CloudError> {
    let map = actions
        .as_object()
        .filter(|m| !m.is_empty())
        .ok_or_else(|| bad("Actions is required."))?;
    let mut roles = Vec::new();
    for (point, list) in map {
        if ![PRE_VERSION, PRE_DEPLOY, ON_START, ON_COMPLETE].contains(&point.as_str()) {
            return Err(bad(format!("MCLE does not run the action point {point}")));
        }
        for a in list.as_array().into_iter().flatten() {
            if !a["Uri"]
                .as_str()
                .is_some_and(|u| u.starts_with("arn:aws:lambda:"))
            {
                return Err(bad("MCLE runs Lambda extension actions only"));
            }
            let role = a["RoleArn"]
                .as_str()
                .ok_or_else(|| bad("MCLE needs a RoleArn to invoke an extension action"))?;
            roles.push(role.to_string());
        }
    }
    Ok(roles)
}

impl AppConfig {
    fn extensions(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), "appconfig-extensions")
    }

    fn associations(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), "appconfig-extension-associations")
    }

    /// Every version of the extension named by id, name or ARN.
    fn extension(&self, ctx: &RequestContext, ident: &str) -> Result<Vec<Value>, CloudError> {
        let ident = mcle_sdk::util::percent_decode(ident);
        let found = self
            .extensions()
            .list(&ctx.sandbox, &format!("{}/", Self::base(ctx)))
            .into_iter()
            .map(|(_, v)| v)
            .find(|v| {
                let latest = &v["versions"][0];
                [&latest["Id"], &latest["Name"], &latest["Arn"]]
                    .iter()
                    .any(|f| **f == ident.as_str())
                    || ident
                        .starts_with(&format!("{}/", latest["Arn"].as_str().unwrap_or_default()))
            })
            .ok_or_else(|| missing("Extension", &ident))?;
        Ok(found["versions"].as_array().cloned().unwrap_or_default())
    }

    fn save_extension(
        &self,
        ctx: &RequestContext,
        id: &str,
        versions: &[Value],
    ) -> Result<(), CloudError> {
        let mut newest = versions.to_vec();
        newest.sort_by_key(|v| std::cmp::Reverse(v["VersionNumber"].as_u64()));
        let key = format!("{}/{id}", Self::base(ctx));
        self.extensions()
            .put(&ctx.sandbox, &key, &json!({ "versions": newest }))
    }

    fn create_extension(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let name = b["Name"]
            .as_str()
            .filter(|n| !n.is_empty())
            .ok_or_else(|| bad("Name is required."))?;
        check_actions(&b["Actions"])?;
        let latest = input
            .header("latest-version-number")
            .and_then(|v| v.parse::<u64>().ok());
        let (id, mut versions) = match self.extension(ctx, name) {
            Ok(versions) => {
                let current = versions[0]["VersionNumber"].as_u64().unwrap_or(0);
                if latest != Some(current) {
                    return Err(err(
                        ErrorKind::Conflict,
                        "ConflictException",
                        format!("Extension {name} already exists."),
                    ));
                }
                (
                    versions[0]["Id"].as_str().unwrap_or_default().to_string(),
                    versions,
                )
            }
            Err(_) => (self.new_id(), Vec::new()),
        };
        let number = versions
            .first()
            .and_then(|v| v["VersionNumber"].as_u64())
            .unwrap_or(0)
            + 1;
        let (account, region) = scope(ctx);
        let made = json!({"Id": id, "Name": name, "VersionNumber": number,
            "Arn": format!("arn:aws:appconfig:{region}:{account}:extension/{id}"),
            "Description": b["Description"], "Actions": b["Actions"], "Parameters": b["Parameters"],
            "_tags": tags_in(b)});
        versions.push(made.clone());
        self.save_extension(ctx, &id, &versions)?;
        Ok(OpOutput::json_status(201, visible(&made)))
    }

    fn association(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        self.associations()
            .get(&ctx.sandbox, &format!("{}/{id}", Self::base(ctx)))
            .ok_or_else(|| missing("Extension association", id))
    }

    fn all_associations(&self, ctx: &RequestContext) -> Vec<Value> {
        self.associations()
            .list(&ctx.sandbox, &format!("{}/", Self::base(ctx)))
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    /// Tags of an extension (kept on its newest version) or of an association.
    pub(crate) fn extension_tags(
        &self,
        ctx: &RequestContext,
        op: &str,
        arn: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = arn.split('/').nth(1).unwrap_or_default();
        let association = arn.contains(":extensionassociation/");
        let (mut versions, mut linked) = match association {
            true => (Vec::new(), self.association(ctx, id)?),
            false => (self.extension(ctx, id)?, Value::Null),
        };
        let target = match association {
            true => &mut linked,
            false => &mut versions[0],
        };
        let mut tags = target["_tags"].as_object().cloned().unwrap_or_default();
        match op {
            "ListTagsForResource" => return Ok(OpOutput::json(json!({ "Tags": tags }))),
            "TagResource" => {
                tags.extend(input.body["Tags"].as_object().cloned().unwrap_or_default())
            }
            _ => {
                for (_, key) in input.query.iter().filter(|(k, _)| k == "tagKeys") {
                    tags.remove(key);
                }
            }
        }
        target["_tags"] = Value::Object(tags);
        match association {
            true => self.associations().put(
                &ctx.sandbox,
                &format!("{}/{id}", Self::base(ctx)),
                &linked,
            )?,
            false => self.save_extension(ctx, id, &versions)?,
        }
        Ok(OpOutput::empty(204))
    }

    pub(crate) fn extension_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let ok = |v: Value| Ok(OpOutput::json(v));
        let wanted = input
            .query("version_number")
            .or_else(|| input.query("version"))
            .and_then(|v| v.parse::<u64>().ok());
        match op {
            "CreateExtension" => self.create_extension(ctx, input),
            "ListExtensions" => {
                let items: Vec<Value> = self
                    .extensions()
                    .list(&ctx.sandbox, &format!("{}/", Self::base(ctx)))
                    .into_iter()
                    .map(|(_, v)| v["versions"][0].clone())
                    .filter(|v| input.query("name").is_none_or(|n| v["Name"] == n))
                    .map(|v| {
                        json!({"Id": v["Id"], "Name": v["Name"], "VersionNumber": v["VersionNumber"],
                            "Arn": v["Arn"], "Description": v["Description"]})
                    })
                    .collect();
                ok(json!({ "Items": items }))
            }
            "GetExtension" | "UpdateExtension" | "DeleteExtension" => {
                let ident = input.param("ExtensionIdentifier").unwrap_or_default();
                let mut versions = self.extension(ctx, ident)?;
                let number = wanted
                    .or_else(|| b["VersionNumber"].as_u64())
                    .or_else(|| versions[0]["VersionNumber"].as_u64())
                    .unwrap_or(1);
                let at = versions
                    .iter()
                    .position(|v| v["VersionNumber"] == number)
                    .ok_or_else(|| missing("Extension version", &number.to_string()))?;
                let id = versions[0]["Id"].as_str().unwrap_or_default().to_string();
                match op {
                    "GetExtension" => ok(visible(&versions[at])),
                    "UpdateExtension" => {
                        if !b["Actions"].is_null() {
                            check_actions(&b["Actions"])?;
                        }
                        for k in ["Description", "Actions", "Parameters"] {
                            if !b[k].is_null() {
                                versions[at][k] = b[k].clone();
                            }
                        }
                        self.save_extension(ctx, &id, &versions)?;
                        ok(visible(&versions[at]))
                    }
                    _ => {
                        let used = self.all_associations(ctx).iter().any(|a| {
                            a["ExtensionArn"] == versions[at]["Arn"]
                                && a["ExtensionVersionNumber"] == number
                        });
                        if used {
                            return Err(bad(
                                "The extension version has associations; delete them first.",
                            ));
                        }
                        versions.remove(at);
                        if versions.is_empty() {
                            self.extensions()
                                .delete(&ctx.sandbox, &format!("{}/{id}", Self::base(ctx)));
                        } else {
                            self.save_extension(ctx, &id, &versions)?;
                        }
                        Ok(OpOutput::empty(204))
                    }
                }
            }
            "CreateExtensionAssociation" => {
                let versions =
                    self.extension(ctx, b["ExtensionIdentifier"].as_str().unwrap_or_default())?;
                let number = b["ExtensionVersionNumber"]
                    .as_u64()
                    .or_else(|| versions[0]["VersionNumber"].as_u64());
                let version = versions
                    .iter()
                    .find(|v| v["VersionNumber"].as_u64() == number)
                    .ok_or_else(|| missing("Extension version", ""))?;
                let resource = b["ResourceIdentifier"]
                    .as_str()
                    .filter(|r| r.starts_with("arn:aws:appconfig:"))
                    .ok_or_else(|| bad("ResourceIdentifier must be the ARN of an application, environment or configuration profile."))?;
                self.tag_target(ctx, resource)?;
                if self
                    .all_associations(ctx)
                    .iter()
                    .any(|a| a["ResourceArn"] == resource && a["ExtensionArn"] == version["Arn"])
                {
                    return Err(err(
                        ErrorKind::Conflict,
                        "ConflictException",
                        "The extension is already associated with the resource.",
                    ));
                }
                let id = self.new_id();
                let (account, region) = scope(ctx);
                let made = json!({"Id": id, "ExtensionArn": version["Arn"], "ResourceArn": resource,
                    "ExtensionVersionNumber": number, "Parameters": b["Parameters"],
                    "Arn": format!("arn:aws:appconfig:{region}:{account}:extensionassociation/{id}")});
                self.associations().put(
                    &ctx.sandbox,
                    &format!("{}/{id}", Self::base(ctx)),
                    &made,
                )?;
                Ok(OpOutput::json_status(201, made))
            }
            "ListExtensionAssociations" => {
                let resource = input
                    .query("resource_identifier")
                    .map(mcle_sdk::util::percent_decode);
                let extension = match input.query("extension_identifier") {
                    Some(e) => Some(self.extension(ctx, e)?[0]["Arn"].clone()),
                    None => None,
                };
                let items: Vec<Value> = self
                    .all_associations(ctx)
                    .into_iter()
                    .filter(|a| resource.as_ref().is_none_or(|r| a["ResourceArn"] == r.as_str()))
                    .filter(|a| extension.as_ref().is_none_or(|e| a["ExtensionArn"] == *e))
                    .map(|a| json!({"Id": a["Id"], "ExtensionArn": a["ExtensionArn"], "ResourceArn": a["ResourceArn"]}))
                    .collect();
                ok(json!({ "Items": items }))
            }
            _ => {
                let id = input.param("ExtensionAssociationId").unwrap_or_default();
                let mut found = self.association(ctx, id)?;
                let key = format!("{}/{id}", Self::base(ctx));
                match op {
                    "GetExtensionAssociation" => ok(visible(&found)),
                    "UpdateExtensionAssociation" => {
                        found["Parameters"] = b["Parameters"].clone();
                        self.associations().put(&ctx.sandbox, &key, &found)?;
                        ok(visible(&found))
                    }
                    _ => {
                        self.associations().delete(&ctx.sandbox, &key);
                        Ok(OpOutput::empty(204))
                    }
                }
            }
        }
    }

    /// Asks IAM whether the caller may give each action's role to AppConfig.
    pub(crate) async fn check_extension_roles(
        &self,
        ctx: &RequestContext,
        actions: &Value,
    ) -> Result<(), CloudError> {
        if actions.is_null() {
            return Ok(());
        }
        for role in check_actions(actions)? {
            targets::pass_role(&self.host, ctx, &role, "appconfig.amazonaws.com").await?;
        }
        Ok(())
    }

    /// The actions associated with any of `resources` at `point`, with their parameters.
    fn actions_at(
        &self,
        ctx: &RequestContext,
        resources: &[String],
        point: &str,
    ) -> Vec<(Value, Value)> {
        let mut out = Vec::new();
        for a in self.all_associations(ctx) {
            if !resources.iter().any(|r| a["ResourceArn"] == r.as_str()) {
                continue;
            }
            let Ok(versions) = self.extension(ctx, a["ExtensionArn"].as_str().unwrap_or_default())
            else {
                continue;
            };
            let version = versions
                .iter()
                .find(|v| v["VersionNumber"] == a["ExtensionVersionNumber"]);
            for action in version
                .and_then(|v| v["Actions"][point].as_array())
                .into_iter()
                .flatten()
            {
                out.push((action.clone(), a["Parameters"].clone()));
            }
        }
        out
    }

    async fn invoke_action(
        &self,
        ctx: &RequestContext,
        point: &str,
        action: &Value,
        parameters: &Value,
        event: &Value,
    ) -> Result<Value, CloudError> {
        let function = action["Uri"].as_str().unwrap_or_default();
        let role = action["RoleArn"].as_str().unwrap_or_default();
        let invocation = self.new_id();
        let mut payload = event.clone();
        payload["InvocationId"] = json!(invocation);
        payload["Parameters"] = if parameters.is_null() {
            json!({})
        } else {
            parameters.clone()
        };
        payload["Type"] = json!(camel(point));
        let who = targets::As {
            sandbox: &ctx.sandbox,
            principal: targets::role_principal(role, "appconfig", &invocation, function),
            origin: targets::resource_id(function),
            depth: 1,
        };
        let out = targets::invoke(
            &self.host,
            who,
            function,
            targets::lambda_call(function, &payload),
        )
        .await?;
        if let Some(why) = targets::undelivered(&out) {
            return Err(bad(format!("The extension action {point} failed: {why}")));
        }
        let answer = targets::response_json(&out);
        if let Some(e) = answer["Error"].as_str() {
            return Err(bad(format!(
                "{e}: {}",
                answer["Message"].as_str().unwrap_or_default()
            )));
        }
        Ok(answer)
    }

    /// Runs the actions that may change `content` (base64) before it is stored or deployed.
    async fn transform(
        &self,
        ctx: &RequestContext,
        resources: &[String],
        point: &str,
        mut event: Value,
        mut content: String,
    ) -> Result<String, CloudError> {
        for (action, parameters) in self.actions_at(ctx, resources, point) {
            event["Content"] = json!(content);
            let answer = self
                .invoke_action(ctx, point, &action, &parameters, &event)
                .await?;
            if let Some(changed) = answer["Content"].as_str() {
                content = changed.to_string();
            }
        }
        Ok(content)
    }

    fn resource_arns(
        ctx: &RequestContext,
        app: &str,
        env: Option<&str>,
        profile: &str,
    ) -> Vec<String> {
        let (account, region) = scope(ctx);
        let base = format!("arn:aws:appconfig:{region}:{account}:application/{app}");
        let mut out = vec![
            base.clone(),
            format!("{base}/configurationprofile/{profile}"),
        ];
        if let Some(env) = env {
            out.push(format!("{base}/environment/{env}"));
        }
        out
    }

    pub(crate) async fn version_with_actions(
        &self,
        ctx: &RequestContext,
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let app = self.app(ctx, &input)?;
        let pid = input.param("ConfigurationProfileId").unwrap_or_default();
        if let Some(profile) = resolve(self.crud(), ctx, PROFILE, &app.id, pid) {
            let resources = Self::resource_arns(ctx, &app.name, None, &profile.name);
            let engine = base64::engine::general_purpose::STANDARD;
            let before = engine.encode(&input.raw);
            let event = json!({"Application": {"Id": app.name},
                "ConfigurationProfile": {"Id": profile.name, "Name": profile.body["Name"]},
                "ContentType": input.header("content-type")});
            let after = self
                .transform(ctx, &resources, PRE_VERSION, event, before.clone())
                .await?;
            if after != before {
                input.raw = engine
                    .decode(&after)
                    .map_err(|_| bad("The extension returned content that is not base64."))?
                    .into();
            }
            crate::validators::check_schemas(&profile, &input.raw)?;
        }
        let _turn = crate::turn();
        self.op(ctx, "CreateHostedConfigurationVersion", &input)
    }

    pub(crate) async fn deploy_with_actions(
        &self,
        ctx: &RequestContext,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let env = self.child(ctx, &input, ENV, "EnvironmentId", "Environment")?;
        let app = self.app(ctx, &input)?;
        let pid = input.body["ConfigurationProfileId"]
            .as_str()
            .unwrap_or_default();
        let version = input.body["ConfigurationVersion"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let Some(profile) = resolve(self.crud(), ctx, PROFILE, &app.id, pid) else {
            let _turn = crate::turn();
            return self.start_deployment(ctx, &input, None);
        };
        let resources = Self::resource_arns(ctx, &app.name, Some(&env.name), &profile.name);
        let event = json!({"Application": {"Id": app.name}, "Environment": {"Id": env.name},
            "ConfigurationProfile": {"Id": profile.name, "Name": profile.body["Name"]},
            "ConfigurationVersion": version});
        let (content, _, _) = self.resolve_content(ctx, &app.name, &profile.body, &version)?;
        let mut changed = None;
        if !self.actions_at(ctx, &resources, PRE_DEPLOY).is_empty() {
            changed = Some(
                self.transform(ctx, &resources, PRE_DEPLOY, event.clone(), content.clone())
                    .await?,
            );
        }
        let deployed = changed.as_deref().unwrap_or(&content);
        self.validate(ctx, &app.name, &profile, &version, deployed)
            .await?;
        let out = {
            let _turn = crate::turn();
            self.start_deployment(ctx, &input, changed)?
        };
        for point in [ON_START, ON_COMPLETE] {
            for (action, parameters) in self.actions_at(ctx, &resources, point) {
                // A notification: the deployment has happened whatever the function says.
                let _ = self
                    .invoke_action(ctx, point, &action, &parameters, &event)
                    .await;
            }
        }
        Ok(out)
    }
}

fn visible(extension: &Value) -> Value {
    let mut out = extension.clone();
    if let Some(o) = out.as_object_mut() {
        o.retain(|k, v| !k.starts_with('_') && !v.is_null());
    }
    out
}
