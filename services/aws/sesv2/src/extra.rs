//! Identity settings, bulk sends, contact lists and dedicated IP pools.

use crate::{label, opt, required, SesV2, API};
use mcle_cloud_aws::ses::{exists, invalid, not_found, reject, scope_parts};
use mcle_sdk::{CloudError, OpInput, RequestContext, Store};
use serde_json::{json, Value};

impl SesV2 {
    fn book(&self, ctx: &RequestContext) -> (Store<Value>, String) {
        let (account, region) = scope_parts(&ctx.scope);
        (
            Store::new(self.ses.host.state.clone(), "aws-sesv2"),
            format!("{account}/{region}/"),
        )
    }

    fn stored(&self, ctx: &RequestContext, key: &str, what: &str) -> Result<Value, CloudError> {
        let (store, p) = self.book(ctx);
        store
            .get(&ctx.sandbox, &format!("{p}{key}"))
            .ok_or_else(|| not_found(API, "", format!("{what} does not exist.")))
    }

    fn all(&self, ctx: &RequestContext, prefix: &str) -> Vec<Value> {
        let (store, p) = self.book(ctx);
        store
            .list(&ctx.sandbox, &format!("{p}{prefix}"))
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    pub(crate) fn write(
        &self,
        ctx: &RequestContext,
        key: &str,
        v: &Value,
    ) -> Result<(), CloudError> {
        let (store, p) = self.book(ctx);
        store.put(&ctx.sandbox, &format!("{p}{key}"), v)
    }

    fn drop_key(&self, ctx: &RequestContext, key: &str) {
        let (store, p) = self.book(ctx);
        store.delete(&ctx.sandbox, &format!("{p}{key}"));
    }

    /// The contact list or IP pool an ARN names, with its key.
    pub(crate) fn booked(
        &self,
        ctx: &RequestContext,
        arn: &str,
    ) -> Option<Result<(String, Value), CloudError>> {
        let key = [
            (":contact-list/", "list/"),
            (":dedicated-ip-pool/", "pool/"),
        ]
        .iter()
        .find_map(|(mark, prefix)| arn.split_once(mark).map(|(_, n)| format!("{prefix}{n}")))?;
        Some(self.stored(ctx, &key, arn).map(|v| (key, v)))
    }

    fn identity_settings(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let body = &input.body;
        let mut i = self.identity(ctx, &label(input, "EmailIdentity"))?;
        let mut out = json!({});
        match op {
            "PutEmailIdentityConfigurationSetAttributes" => {
                if let Some(set) = body["ConfigurationSetName"].as_str() {
                    self.ses
                        .config_set(ctx, set)
                        .ok_or_else(|| mcle_cloud_aws::ses::config_set_missing(API, set))?;
                }
                i.attributes["configurationSet"] = body["ConfigurationSetName"].clone();
            }
            "PutEmailIdentityDkimAttributes" => {
                i.attributes["dkimDisabled"] = json!(body["SigningEnabled"] != true);
            }
            "PutEmailIdentityFeedbackAttributes" => {
                i.attributes["forwardingDisabled"] = json!(body["EmailForwardingEnabled"] != true);
            }
            "PutEmailIdentityDkimSigningAttributes" => {
                if body["SigningAttributesOrigin"] != "AWS_SES" {
                    return Err(mcle_cloud_aws::ses::unsupported("bring-your-own DKIM"));
                }
                out = json!({"DkimStatus": "SUCCESS",
                    "DkimTokens": Self::identity_output(&i)["DkimAttributes"]["Tokens"]});
            }
            _ => {
                let behavior = match body["BehaviorOnMxFailure"].as_str() {
                    Some("REJECT_MESSAGE") => "RejectMessage",
                    _ => "UseDefaultValue",
                };
                i.attributes["mailFrom"] =
                    match body["MailFromDomain"].as_str().filter(|d| !d.is_empty()) {
                        Some(d) => json!({"domain": d, "behavior": behavior}),
                        None => Value::Null,
                    };
            }
        }
        self.ses.mail.put_identity(&ctx.sandbox, &ctx.scope, &i);
        Ok(out)
    }

    fn bulk(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        reject(
            body,
            &["FromEmailAddressIdentityArn", "EndpointId", "TenantName"],
        )?;
        let template = &body["DefaultContent"]["Template"];
        if template.is_null() {
            return Err(invalid(API, "DefaultContent.Template is required."));
        }
        let entries = body["BulkEmailEntries"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if entries.is_empty() || entries.len() > 50 {
            return Err(invalid(API, "BulkEmailEntries must hold 1 to 50 entries."));
        }
        let data =
            |v: &Value| -> Result<Value, CloudError> { self.ses.template_data(API, v.as_str()) };
        let defaults = data(&template["TemplateData"])?;
        let mut results = Vec::new();
        for e in &entries {
            let one = || -> Result<Value, CloudError> {
                let mut merged = defaults.clone();
                let own = data(
                    &e["ReplacementEmailContent"]["ReplacementTemplate"]["ReplacementTemplateData"],
                )?;
                if let (Some(into), Some(from)) = (merged.as_object_mut(), own.as_object()) {
                    into.extend(from.clone());
                }
                let mut content = template.clone();
                content["TemplateData"] = json!(merged.to_string());
                if !e["ReplacementHeaders"].is_null() {
                    content["Headers"] = e["ReplacementHeaders"].clone();
                }
                let mut tags = body["DefaultEmailTags"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                tags.extend(e["ReplacementTags"].as_array().cloned().unwrap_or_default());
                let mut one = json!({"Destination": e["Destination"], "Content": {"Template": content},
                    "EmailTags": tags});
                for k in [
                    "FromEmailAddress",
                    "ReplyToAddresses",
                    "ConfigurationSetName",
                ] {
                    if !body[k].is_null() {
                        one[k] = body[k].clone();
                    }
                }
                self.send(ctx, &one)
            };
            results.push(match one() {
                Ok(v) => json!({"Status": "SUCCESS", "MessageId": v["MessageId"]}),
                Err(e) => json!({"Status": "FAILED", "Error": e.message}),
            });
        }
        Ok(json!({ "BulkEmailEntryResults": results }))
    }

    fn contacts(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let body = &input.body;
        let now = self.epoch();
        if op == "ListContactLists" {
            let lists: Vec<Value> = self
                .all(ctx, "list/")
                .iter()
                .map(|l| json!({"ContactListName": l["ContactListName"], "LastUpdatedTimestamp": l["LastUpdatedTimestamp"]}))
                .collect();
            return Ok(json!({ "ContactLists": lists }));
        }
        if op == "CreateContactList" {
            let name = required(&body["ContactListName"], "ContactListName")?;
            if self
                .all(ctx, "list/")
                .iter()
                .any(|l| l["ContactListName"] == name)
            {
                return Err(exists(API, format!("Contact list {name} already exists.")));
            }
            if !self.all(ctx, "list/").is_empty() {
                return Err(invalid(API, "Maximum number of contact lists reached.")
                    .with_code("LimitExceededException"));
            }
            let mut list = body.clone();
            list["CreatedTimestamp"] = json!(now);
            list["LastUpdatedTimestamp"] = json!(now);
            self.write(ctx, &format!("list/{name}"), &list)?;
            return Ok(json!({}));
        }
        let name = label(input, "ContactListName");
        let key = format!("list/{name}");
        let mut list = self.stored(ctx, &key, &format!("Contact list {name}"))?;
        let contacts = format!("contact/{name}/");
        match op {
            "GetContactList" => Ok(list),
            "UpdateContactList" => {
                for k in ["Topics", "Description"] {
                    if !body[k].is_null() {
                        list[k] = body[k].clone();
                    }
                }
                list["LastUpdatedTimestamp"] = json!(now);
                self.write(ctx, &key, &list)?;
                Ok(json!({}))
            }
            "DeleteContactList" => {
                for c in self.all(ctx, &contacts) {
                    self.drop_key(
                        ctx,
                        &format!(
                            "{contacts}{}",
                            c["EmailAddress"].as_str().unwrap_or_default()
                        ),
                    );
                }
                self.drop_key(ctx, &key);
                Ok(json!({}))
            }
            "CreateContact" => {
                let email = required(&body["EmailAddress"], "EmailAddress")?;
                let at = format!("{contacts}{email}");
                if self.stored(ctx, &at, "Contact").is_ok() {
                    return Err(exists(API, format!("Contact {email} already exists.")));
                }
                let mut contact = body.clone();
                if let Some(o) = contact.as_object_mut() {
                    o.remove("ContactListName");
                }
                if contact["UnsubscribeAll"].is_null() {
                    contact["UnsubscribeAll"] = json!(false);
                }
                contact["CreatedTimestamp"] = json!(now);
                contact["LastUpdatedTimestamp"] = json!(now);
                self.write(ctx, &at, &contact)?;
                Ok(json!({}))
            }
            "ListContacts" => {
                reject(body, &["Filter"])?;
                Ok(json!({ "Contacts": self.all(ctx, &contacts) }))
            }
            _ => {
                let email = label(input, "EmailAddress");
                let at = format!("{contacts}{email}");
                let mut contact = self.stored(ctx, &at, &format!("Contact {email}"))?;
                match op {
                    "GetContact" => {
                        contact["ContactListName"] = json!(name);
                        Ok(contact)
                    }
                    "UpdateContact" => {
                        for k in ["TopicPreferences", "UnsubscribeAll", "AttributesData"] {
                            if !body[k].is_null() {
                                contact[k] = body[k].clone();
                            }
                        }
                        contact["LastUpdatedTimestamp"] = json!(now);
                        self.write(ctx, &at, &contact)?;
                        Ok(json!({}))
                    }
                    _ => {
                        self.drop_key(ctx, &at);
                        Ok(json!({}))
                    }
                }
            }
        }
    }

    fn pools(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let body = &input.body;
        if op == "ListDedicatedIpPools" {
            let names: Vec<Value> = self
                .all(ctx, "pool/")
                .into_iter()
                .map(|p| p["PoolName"].clone())
                .collect();
            return Ok(json!({ "DedicatedIpPools": names }));
        }
        if op == "CreateDedicatedIpPool" {
            let name = required(&body["PoolName"], "PoolName")?;
            let key = format!("pool/{name}");
            if self.stored(ctx, &key, "Pool").is_ok() {
                return Err(exists(
                    API,
                    format!("Dedicated IP pool {name} already exists."),
                ));
            }
            let mode = opt(&body["ScalingMode"]).unwrap_or_else(|| "STANDARD".into());
            let tags = body["Tags"].as_array().cloned().unwrap_or_default();
            self.write(
                ctx,
                &key,
                &json!({"PoolName": name, "ScalingMode": mode, "Tags": tags}),
            )?;
            return Ok(json!({}));
        }
        let name = label(input, "PoolName");
        let key = format!("pool/{name}");
        let mut pool = self.stored(ctx, &key, &format!("Dedicated IP pool {name}"))?;
        Ok(match op {
            "GetDedicatedIpPool" => {
                json!({"DedicatedIpPool": {"PoolName": pool["PoolName"], "ScalingMode": pool["ScalingMode"]}})
            }
            "DeleteDedicatedIpPool" => {
                self.drop_key(ctx, &key);
                json!({})
            }
            _ => {
                pool["ScalingMode"] = body["ScalingMode"].clone();
                self.write(ctx, &key, &pool)?;
                json!({})
            }
        })
    }

    /// `None` when `op` is not one of these.
    pub(crate) fn extra(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Option<Result<Value, CloudError>> {
        Some(match op {
            "PutEmailIdentityConfigurationSetAttributes"
            | "PutEmailIdentityDkimAttributes"
            | "PutEmailIdentityFeedbackAttributes"
            | "PutEmailIdentityDkimSigningAttributes"
            | "PutEmailIdentityMailFromAttributes" => self.identity_settings(ctx, op, input),
            "SendBulkEmail" => self.bulk(ctx, &input.body),
            "PutConfigurationSetSendingOptions" => self.set(ctx, input).and_then(|mut set| {
                set.sending_disabled = input.body["SendingEnabled"] != true;
                self.ses.put_config_set(ctx, &set)?;
                Ok(json!({}))
            }),
            _ if op.contains("Contact") => self.contacts(ctx, op, input),
            _ if op.contains("DedicatedIpPool") => self.pools(ctx, op, input),
            _ => return None,
        })
    }
}
