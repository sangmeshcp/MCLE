//! Receipt rules and filters, identity settings and configuration sets of the v1 API.

use crate::{kind, map_response, required, SesV1, API};
use mcle_cloud_aws::ses::{
    config_set_missing, exists, invalid, not_found, scope_parts, strings, unsupported, ConfigSet,
    Destination,
};
use mcle_engine_mail::Identity;
use mcle_sdk::{CloudError, OpOutput, RequestContext, Store};
use serde_json::{json, Map, Value};

const EVENTS: [(&str, &str); 7] = [
    ("send", "SEND"),
    ("reject", "REJECT"),
    ("bounce", "BOUNCE"),
    ("complaint", "COMPLAINT"),
    ("delivery", "DELIVERY"),
    ("renderingFailure", "RENDERING_FAILURE"),
    ("deliveryDelay", "DELIVERY_DELAY"),
];

fn flag(v: &Value) -> bool {
    v == &json!(true) || v == "true"
}

fn rules(set: &Value) -> Vec<Value> {
    set["Rules"].as_array().cloned().unwrap_or_default()
}

fn no_set(name: &str) -> CloudError {
    not_found(
        API,
        "RuleSetDoesNotExist",
        format!("Rule set does not exist: {name}"),
    )
}

fn no_rule(name: &str) -> CloudError {
    not_found(
        API,
        "RuleDoesNotExist",
        format!("Rule does not exist: {name}"),
    )
}

/// Puts `rule` after the rule named `after`, or first.
fn place(all: &mut Vec<Value>, rule: Value, after: Option<&str>) -> Result<(), CloudError> {
    let at = match after.filter(|a| !a.is_empty()) {
        Some(a) => {
            all.iter()
                .position(|r| r["Name"] == a)
                .ok_or_else(|| no_rule(a))?
                + 1
        }
        None => 0,
    };
    all.insert(at, rule);
    Ok(())
}

impl SesV1 {
    fn store(&self, ctx: &RequestContext) -> (Store<Value>, String) {
        let (account, region) = scope_parts(&ctx.scope);
        (
            Store::new(self.ses.host.state.clone(), "aws-ses-receipt"),
            format!("{account}/{region}/"),
        )
    }

    fn rule_set(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        let (store, p) = self.store(ctx);
        store
            .get(&ctx.sandbox, &format!("{p}set/{name}"))
            .ok_or_else(|| no_set(name))
    }

    fn save_set(&self, ctx: &RequestContext, set: &Value) -> Result<(), CloudError> {
        let (store, p) = self.store(ctx);
        let name = set["Metadata"]["Name"].as_str().unwrap_or_default();
        store.put(&ctx.sandbox, &format!("{p}set/{name}"), set)
    }

    fn active(&self, ctx: &RequestContext) -> Option<String> {
        let (store, p) = self.store(ctx);
        store
            .get(&ctx.sandbox, &format!("{p}active"))
            .and_then(|v| v.as_str().map(str::to_string))
    }

    fn receipt(&self, ctx: &RequestContext, op: &str, body: &Value) -> Result<Value, CloudError> {
        let (store, p) = self.store(ctx);
        let sb = &ctx.sandbox;
        let set_name = || required(body, &["RuleSetName"]);
        Ok(match op {
            "CreateReceiptRuleSet" | "CloneReceiptRuleSet" => {
                let name = set_name()?;
                let copied = match op {
                    "CloneReceiptRuleSet" => {
                        rules(&self.rule_set(ctx, required(body, &["OriginalRuleSetName"])?)?)
                    }
                    _ => Vec::new(),
                };
                if self.rule_set(ctx, name).is_ok() {
                    return Err(exists(API, format!("Rule set already exists: {name}"))
                        .with_code("AlreadyExists"));
                }
                self.save_set(ctx, &json!({"Metadata": {"Name": name, "CreatedTimestamp": self.ses.now()}, "Rules": copied}))?;
                json!({})
            }
            "DeleteReceiptRuleSet" => {
                let name = set_name()?;
                if self.active(ctx).as_deref() == Some(name) {
                    return Err(
                        invalid(API, format!("Cannot delete active rule set: {name}"))
                            .with_code("CannotDelete"),
                    );
                }
                store.delete(sb, &format!("{p}set/{name}"));
                json!({})
            }
            "DescribeReceiptRuleSet" => self.rule_set(ctx, set_name()?)?,
            "DescribeActiveReceiptRuleSet" => match self.active(ctx) {
                Some(name) => self.rule_set(ctx, &name)?,
                None => json!({}),
            },
            "SetActiveReceiptRuleSet" => {
                match body["RuleSetName"].as_str().filter(|n| !n.is_empty()) {
                    Some(name) => {
                        self.rule_set(ctx, name)?;
                        store.put(sb, &format!("{p}active"), &json!(name))?;
                    }
                    None => {
                        store.delete(sb, &format!("{p}active"));
                    }
                }
                json!({})
            }
            "ListReceiptRuleSets" => {
                let sets: Vec<Value> = store
                    .list(sb, &format!("{p}set/"))
                    .into_iter()
                    .map(|(_, s)| s["Metadata"].clone())
                    .collect();
                json!({ "RuleSets": sets })
            }
            "CreateReceiptRule" | "UpdateReceiptRule" => {
                let mut set = self.rule_set(ctx, set_name()?)?;
                let rule = body["Rule"].clone();
                let name = required(body, &["Rule", "Name"])?.to_string();
                let mut all = rules(&set);
                let at = all.iter().position(|r| r["Name"] == name.as_str());
                if op == "CreateReceiptRule" {
                    if at.is_some() {
                        return Err(exists(API, format!("Rule already exists: {name}"))
                            .with_code("AlreadyExists"));
                    }
                    place(&mut all, rule, body["After"].as_str())?;
                } else {
                    all[at.ok_or_else(|| no_rule(&name))?] = rule;
                }
                set["Rules"] = json!(all);
                self.save_set(ctx, &set)?;
                json!({})
            }
            "DeleteReceiptRule" | "SetReceiptRulePosition" => {
                let mut set = self.rule_set(ctx, set_name()?)?;
                let name = required(body, &["RuleName"])?;
                let mut all = rules(&set);
                let at = all.iter().position(|r| r["Name"] == name);
                match (op, at) {
                    ("DeleteReceiptRule", at) => {
                        if let Some(at) = at {
                            all.remove(at);
                        }
                    }
                    (_, Some(at)) => {
                        let rule = all.remove(at);
                        place(&mut all, rule, body["After"].as_str())?;
                    }
                    _ => return Err(no_rule(name)),
                }
                set["Rules"] = json!(all);
                self.save_set(ctx, &set)?;
                json!({})
            }
            "DescribeReceiptRule" => {
                let set = self.rule_set(ctx, set_name()?)?;
                let name = required(body, &["RuleName"])?;
                let rule = rules(&set)
                    .into_iter()
                    .find(|r| r["Name"] == name)
                    .ok_or_else(|| no_rule(name))?;
                json!({ "Rule": rule })
            }
            "ReorderReceiptRuleSet" => {
                let mut set = self.rule_set(ctx, set_name()?)?;
                let all = rules(&set);
                let wanted = strings(&body["RuleNames"]);
                let ordered: Vec<Value> = wanted
                    .iter()
                    .filter_map(|n| all.iter().find(|r| r["Name"] == n.as_str()).cloned())
                    .collect();
                if wanted.len() != all.len() || ordered.len() != all.len() {
                    return Err(invalid(
                        API,
                        "RuleNames must name every rule of the set once.",
                    ));
                }
                set["Rules"] = json!(ordered);
                self.save_set(ctx, &set)?;
                json!({})
            }
            "CreateReceiptFilter" => {
                let name = required(body, &["Filter", "Name"])?;
                let key = format!("{p}filter/{name}");
                if !store.insert_new(sb, &key, &body["Filter"])? {
                    return Err(exists(API, format!("Filter already exists: {name}"))
                        .with_code("AlreadyExists"));
                }
                json!({})
            }
            "DeleteReceiptFilter" => {
                store.delete(
                    sb,
                    &format!("{p}filter/{}", required(body, &["FilterName"])?),
                );
                json!({})
            }
            _ => {
                let filters: Vec<Value> = store
                    .list(sb, &format!("{p}filter/"))
                    .into_iter()
                    .map(|(_, v)| v)
                    .collect();
                json!({ "Filters": filters })
            }
        })
    }

    fn identity_of(&self, ctx: &RequestContext, name: &str) -> Result<Identity, CloudError> {
        self.ses
            .mail
            .identity(&ctx.sandbox, &ctx.scope, name)
            .ok_or_else(|| invalid(API, format!("Identity <{name}> does not exist.")))
    }

    fn keep(&self, ctx: &RequestContext, identity: &Identity) {
        self.ses
            .mail
            .put_identity(&ctx.sandbox, &ctx.scope, identity);
    }

    fn dkim_tokens(identity: &Identity) -> Vec<String> {
        let token = identity.attributes["token"].as_str().unwrap_or_default();
        (0..3)
            .map(|n| format!("{}{n}", token.chars().take(31).collect::<String>()))
            .collect()
    }

    fn identity_settings(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        Ok(match op {
            "VerifyDomainDkim" => {
                let domain = required(body, &["Domain"])?;
                let identity = match self.ses.mail.identity(&ctx.sandbox, &ctx.scope, domain) {
                    Some(i) => i,
                    None => self.ses.verify(ctx, domain, Vec::new()),
                };
                json!({"DkimTokens": Self::dkim_tokens(&identity)})
            }
            "SetIdentityDkimEnabled" => {
                let mut i = self.identity_of(ctx, required(body, &["Identity"])?)?;
                i.attributes["dkimDisabled"] = json!(!flag(&body["DkimEnabled"]));
                self.keep(ctx, &i);
                json!({})
            }
            "SetIdentityMailFromDomain" => {
                let mut i = self.identity_of(ctx, required(body, &["Identity"])?)?;
                i.attributes["mailFrom"] = match body["MailFromDomain"]
                    .as_str()
                    .filter(|d| !d.is_empty())
                {
                    Some(d) => {
                        json!({"domain": d, "behavior": body["BehaviorOnMXFailure"].as_str().unwrap_or("UseDefaultValue")})
                    }
                    None => Value::Null,
                };
                self.keep(ctx, &i);
                json!({})
            }
            "SetIdentityNotificationTopic" => {
                let mut i = self.identity_of(ctx, required(body, &["Identity"])?)?;
                let kind = required(body, &["NotificationType"])?;
                if body["SnsTopic"].as_str().is_some_and(|t| !t.is_empty()) {
                    // Nothing is published for identity notifications, so a topic is refused
                    // instead of being silently unused.
                    return Err(unsupported(
                        "identity notification topics (use a configuration set event destination)",
                    ));
                }
                if !matches!(kind, "Bounce" | "Complaint" | "Delivery") {
                    return Err(invalid(API, "Invalid NotificationType."));
                }
                i.attributes["topics"] = Value::Null;
                self.keep(ctx, &i);
                json!({})
            }
            "SetIdentityFeedbackForwardingEnabled" => {
                let mut i = self.identity_of(ctx, required(body, &["Identity"])?)?;
                i.attributes["forwardingDisabled"] = json!(!flag(&body["ForwardingEnabled"]));
                self.keep(ctx, &i);
                json!({})
            }
            "SetIdentityHeadersInNotificationsEnabled" => {
                let mut i = self.identity_of(ctx, required(body, &["Identity"])?)?;
                let field = format!("headers{}", required(body, &["NotificationType"])?);
                i.attributes[field.as_str()] = json!(flag(&body["Enabled"]));
                self.keep(ctx, &i);
                json!({})
            }
            "PutIdentityPolicy" => {
                let mut i = self.identity_of(ctx, required(body, &["Identity"])?)?;
                let name = required(body, &["PolicyName"])?;
                let policy = required(body, &["Policy"])?;
                if serde_json::from_str::<Value>(policy).is_err() {
                    return Err(invalid(API, "Invalid policy document.").with_code("InvalidPolicy"));
                }
                if i.attributes["policies"].is_null() {
                    i.attributes["policies"] = json!({});
                }
                i.attributes["policies"][name] = json!(policy);
                self.keep(ctx, &i);
                json!({})
            }
            "DeleteIdentityPolicy" => {
                let mut i = self.identity_of(ctx, required(body, &["Identity"])?)?;
                if let Some(all) = i.attributes["policies"].as_object_mut() {
                    all.remove(required(body, &["PolicyName"])?);
                    self.keep(ctx, &i);
                }
                json!({})
            }
            _ => {
                let i = self.identity_of(ctx, required(body, &["Identity"])?)?;
                let names: Vec<&String> = i.attributes["policies"]
                    .as_object()
                    .map(|o| o.keys().collect())
                    .unwrap_or_default();
                json!({ "PolicyNames": names })
            }
        })
    }

    /// The `Get*Attributes` calls, whose result is a map from identity to settings.
    fn attributes(&self, ctx: &RequestContext, op: &str, body: &Value) -> OpOutput {
        let mut found = Map::new();
        for n in strings(&body["Identities"]) {
            let Some(i) = self.ses.mail.identity(&ctx.sandbox, &ctx.scope, &n) else {
                continue;
            };
            let a = &i.attributes;
            let value = match op {
                "GetIdentityDkimAttributes" => {
                    let enabled = !flag(&a["dkimDisabled"]) && kind(&i) == "DOMAIN";
                    let mut v = json!({"DkimEnabled": enabled,
                        "DkimVerificationStatus": if enabled { "Success" } else { "NotStarted" }});
                    if kind(&i) == "DOMAIN" {
                        v["DkimTokens"] = json!(Self::dkim_tokens(&i));
                    }
                    v
                }
                "GetIdentityMailFromDomainAttributes" => match a["mailFrom"]["domain"].as_str() {
                    Some(d) => json!({"MailFromDomain": d, "MailFromDomainStatus": "Success",
                        "BehaviorOnMXFailure": a["mailFrom"]["behavior"]}),
                    None => json!({"BehaviorOnMXFailure": "UseDefaultValue"}),
                },
                _ => json!({"ForwardingEnabled": !flag(&a["forwardingDisabled"]),
                    "HeadersInBounceNotificationsEnabled": flag(&a["headersBounce"]),
                    "HeadersInComplaintNotificationsEnabled": flag(&a["headersComplaint"]),
                    "HeadersInDeliveryNotificationsEnabled": flag(&a["headersDelivery"])}),
            };
            found.insert(n, value);
        }
        let field = match op {
            "GetIdentityDkimAttributes" => "DkimAttributes",
            "GetIdentityMailFromDomainAttributes" => "MailFromDomainAttributes",
            _ => "NotificationAttributes",
        };
        map_response(ctx, field, Value::Object(found))
    }

    fn config_set(&self, ctx: &RequestContext, body: &Value) -> Result<ConfigSet, CloudError> {
        let name = required(body, &["ConfigurationSetName"])?;
        self.ses
            .config_set(ctx, name)
            .ok_or_else(|| config_set_missing(API, name))
    }

    fn configuration(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        Ok(match op {
            "CreateConfigurationSet" => {
                let name = required(body, &["ConfigurationSet", "Name"])?;
                if self.ses.config_set(ctx, name).is_some() {
                    return Err(
                        exists(API, format!("Configuration set <{name}> already exists."))
                            .with_code("ConfigurationSetAlreadyExists"),
                    );
                }
                self.ses.put_config_set(
                    ctx,
                    &ConfigSet {
                        name: name.to_string(),
                        ..ConfigSet::default()
                    },
                )?;
                json!({})
            }
            "DeleteConfigurationSet" => {
                let set = self.config_set(ctx, body)?;
                self.ses.delete_config_set(ctx, &set.name);
                let (store, prefix) = self.store(ctx);
                store.delete(&ctx.sandbox, &format!("{prefix}reputation/{}", set.name));
                json!({})
            }
            "ListConfigurationSets" => {
                let all: Vec<Value> = self
                    .ses
                    .config_sets(ctx)
                    .iter()
                    .map(|s| json!({"Name": s.name}))
                    .collect();
                json!({ "ConfigurationSets": all })
            }
            "DescribeConfigurationSet" => {
                let set = self.config_set(ctx, body)?;
                let wanted = strings(&body["ConfigurationSetAttributeNames"]);
                let mut out = json!({"ConfigurationSet": {"Name": set.name}});
                if wanted.iter().any(|w| w == "eventDestinations") {
                    let all: Vec<Value> = set
                        .destinations
                        .iter()
                        .map(|(n, d)| {
                            let types: Vec<&str> = d.types.iter()
                                .filter_map(|t| EVENTS.iter().find(|e| e.1 == t).map(|e| e.0))
                                .collect();
                            let mut v = json!({"Name": n, "Enabled": d.enabled, "MatchingEventTypes": types});
                            if let Some(arn) = &d.sns_topic {
                                v["SNSDestination"] = json!({ "TopicARN": arn });
                            }
                            v
                        })
                        .collect();
                    out["EventDestinations"] = json!(all);
                }
                if wanted.iter().any(|w| w == "reputationOptions") {
                    let (store, prefix) = self.store(ctx);
                    let metrics = store
                        .get(&ctx.sandbox, &format!("{prefix}reputation/{}", set.name))
                        .is_some();
                    out["ReputationOptions"] = json!({"SendingEnabled": !set.sending_disabled, "ReputationMetricsEnabled": metrics});
                }
                out
            }
            "UpdateConfigurationSetReputationMetricsEnabled" => {
                let set = self.config_set(ctx, body)?;
                let (store, prefix) = self.store(ctx);
                let key = format!("{prefix}reputation/{}", set.name);
                if flag(&body["Enabled"]) {
                    store.put(&ctx.sandbox, &key, &json!(true))?;
                } else {
                    store.delete(&ctx.sandbox, &key);
                }
                json!({})
            }
            "UpdateConfigurationSetSendingEnabled" => {
                let mut set = self.config_set(ctx, body)?;
                set.sending_disabled = !flag(&body["Enabled"]);
                self.ses.put_config_set(ctx, &set)?;
                json!({})
            }
            "DeleteConfigurationSetEventDestination" => {
                let mut set = self.config_set(ctx, body)?;
                let name = required(body, &["EventDestinationName"])?;
                set.destinations.remove(name).ok_or_else(|| {
                    not_found(
                        API,
                        "EventDestinationDoesNotExist",
                        format!("Event destination <{name}> does not exist."),
                    )
                })?;
                self.ses.put_config_set(ctx, &set)?;
                json!({})
            }
            _ => {
                let mut set = self.config_set(ctx, body)?;
                let d = &body["EventDestination"];
                let name = required(body, &["EventDestination", "Name"])?.to_string();
                let found = set.destinations.contains_key(&name);
                if op == "CreateConfigurationSetEventDestination" && found {
                    return Err(
                        exists(API, format!("Event destination <{name}> already exists."))
                            .with_code("EventDestinationAlreadyExists"),
                    );
                }
                if op == "UpdateConfigurationSetEventDestination" && !found {
                    return Err(not_found(
                        API,
                        "EventDestinationDoesNotExist",
                        format!("Event destination <{name}> does not exist."),
                    ));
                }
                if !d["KinesisFirehoseDestination"].is_null()
                    || !d["CloudWatchDestination"].is_null()
                {
                    return Err(unsupported("Firehose and CloudWatch event destinations"));
                }
                let types = strings(&d["MatchingEventTypes"])
                    .iter()
                    .map(|t| {
                        EVENTS
                            .iter()
                            .find(|e| e.0 == t)
                            .map(|e| e.1.to_string())
                            .ok_or_else(|| unsupported(&format!("event type {t}")))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let topic = d["SNSDestination"]["TopicARN"].as_str().map(str::to_string);
                if types.is_empty() || topic.is_none() {
                    return Err(invalid(
                        API,
                        "An event destination needs MatchingEventTypes and an SNS destination.",
                    ));
                }
                set.destinations.insert(
                    name,
                    Destination {
                        enabled: flag(&d["Enabled"]),
                        types,
                        sns_topic: topic,
                        ..Destination::default()
                    },
                );
                self.ses.put_config_set(ctx, &set)?;
                json!({})
            }
        })
    }

    /// `None` when `op` is not one of these.
    pub(crate) fn extra(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Option<Result<OpOutput, CloudError>> {
        let result = match op {
            "GetIdentityDkimAttributes"
            | "GetIdentityMailFromDomainAttributes"
            | "GetIdentityNotificationAttributes" => {
                return Some(Ok(self.attributes(ctx, op, body)))
            }
            "GetIdentityPolicies" => {
                let mut found = Map::new();
                let identity = body["Identity"].as_str().unwrap_or_default();
                let all = match self.identity_of(ctx, identity) {
                    Ok(i) => i.attributes["policies"].clone(),
                    Err(e) => return Some(Err(e)),
                };
                for n in strings(&body["PolicyNames"]) {
                    if !all[n.as_str()].is_null() {
                        found.insert(n.clone(), all[n.as_str()].clone());
                    }
                }
                return Some(Ok(map_response(ctx, "Policies", Value::Object(found))));
            }
            _ if op.contains("ReceiptRule") || op.contains("ReceiptFilter") => {
                self.receipt(ctx, op, body)
            }
            _ if op.contains("ConfigurationSet") => self.configuration(ctx, op, body),
            "VerifyDomainDkim"
            | "SetIdentityDkimEnabled"
            | "SetIdentityMailFromDomain"
            | "SetIdentityNotificationTopic"
            | "SetIdentityFeedbackForwardingEnabled"
            | "SetIdentityHeadersInNotificationsEnabled"
            | "PutIdentityPolicy"
            | "DeleteIdentityPolicy"
            | "ListIdentityPolicies" => self.identity_settings(ctx, op, body),
            "GetAccountSendingEnabled" => Ok(json!({"Enabled": true})),
            "GetSendStatistics" => Ok(json!({"SendDataPoints": []})),
            _ => return None,
        };
        Some(result.map(OpOutput::json))
    }
}
