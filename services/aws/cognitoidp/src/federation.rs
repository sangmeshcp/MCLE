//! Records of external identity providers and the users linked to them, the hosted page's
//! styling, and pool tags. MCLE does not federate sign-in to an external provider.

use crate::{
    cognito_error, fail, invalid, not_found, only, pools, required, users, Cognito, Result,
};
use mcle_engine_directory::Pool;
use mcle_sdk::RequestContext;
use serde_json::{json, Map, Value};

const PROVIDER_TYPES: &[&str] = &[
    "SAML",
    "Facebook",
    "Google",
    "LoginWithAmazon",
    "SignInWithApple",
    "OIDC",
];

/// The names of the providers a pool has.
pub fn provider_names(pool: &Pool) -> Vec<&str> {
    pool.settings["_identityProviders"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, _)| k.as_str())
        .collect()
}

fn no_provider(name: &str) -> mcle_sdk::CloudError {
    not_found(format!("Identity provider {name} does not exist."))
}

impl Cognito {
    fn store_pool(&self, ctx: &RequestContext, pool: &mut Pool) -> Result<()> {
        pool.updated = self.dir.now();
        self.dir
            .save_pool(&ctx.sandbox, pool)
            .map_err(cognito_error)
    }

    pub(crate) fn put_provider(
        &self,
        ctx: &RequestContext,
        body: &Value,
        update: bool,
    ) -> Result<Value> {
        only(
            body,
            &[
                "UserPoolId",
                "ProviderName",
                "ProviderType",
                "ProviderDetails",
                "AttributeMapping",
                "IdpIdentifiers",
            ],
        )?;
        let mut pool = self.pool_of(ctx, body)?;
        let name = required(body, "ProviderName")?;
        let existing = pool.settings["_identityProviders"][name].clone();
        if update && existing.is_null() {
            return Err(no_provider(name));
        }
        if !update && !existing.is_null() {
            return Err(fail(
                "DuplicateProviderException",
                format!("A provider named {name} already exists."),
            ));
        }
        let now = self.dir.now();
        let mut record = if update {
            existing
        } else {
            let kind = required(body, "ProviderType")?;
            if !PROVIDER_TYPES.contains(&kind) {
                return Err(invalid(format!("Invalid ProviderType {kind}")));
            }
            let social = !matches!(kind, "SAML" | "OIDC");
            if name == "COGNITO" || (social && name != kind) {
                return Err(invalid(format!("Invalid ProviderName for {kind}")));
            }
            if !body["ProviderDetails"].is_object() {
                return Err(invalid("ProviderDetails is required"));
            }
            json!({
                "UserPoolId": pool.id, "ProviderName": name, "ProviderType": kind,
                "AttributeMapping": {}, "IdpIdentifiers": [], "CreationDate": now,
            })
        };
        for key in ["ProviderDetails", "AttributeMapping", "IdpIdentifiers"] {
            if !body[key].is_null() {
                record[key] = body[key].clone();
            }
        }
        record["LastModifiedDate"] = json!(now);
        if !pool.settings["_identityProviders"].is_object() {
            pool.settings["_identityProviders"] = json!({});
        }
        pool.settings["_identityProviders"][name] = record.clone();
        self.store_pool(ctx, &mut pool)?;
        Ok(json!({"IdentityProvider": record}))
    }

    pub(crate) fn describe_provider(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let pool = self.pool_of(ctx, body)?;
        let name = required(body, "ProviderName")?;
        match &pool.settings["_identityProviders"][name] {
            Value::Null => Err(no_provider(name)),
            p => Ok(json!({"IdentityProvider": p})),
        }
    }

    pub(crate) fn provider_by_identifier(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value> {
        let pool = self.pool_of(ctx, body)?;
        let id = required(body, "IdpIdentifier")?;
        pool.settings["_identityProviders"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(_, p)| p)
            .find(|p| {
                p["IdpIdentifiers"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|i| i == id))
            })
            .map(|p| json!({"IdentityProvider": p}))
            .ok_or_else(|| no_provider(id))
    }

    pub(crate) fn delete_provider(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let mut pool = self.pool_of(ctx, body)?;
        let name = required(body, "ProviderName")?;
        pool.settings["_identityProviders"]
            .as_object_mut()
            .and_then(|o| o.remove(name))
            .ok_or_else(|| no_provider(name))?;
        self.store_pool(ctx, &mut pool)?;
        Ok(json!({}))
    }

    pub(crate) fn list_providers(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let pool = self.pool_of(ctx, body)?;
        let items = pool.settings["_identityProviders"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(_, p)| {
                json!({
                    "ProviderName": p["ProviderName"], "ProviderType": p["ProviderType"],
                    "CreationDate": p["CreationDate"],
                    "LastModifiedDate": p["LastModifiedDate"],
                })
            })
            .collect();
        Ok(pools::paged(
            "Providers",
            items,
            body,
            "MaxResults",
            "NextToken",
        ))
    }

    /// Adds or removes an external identity in a user's `identities` attribute.
    pub(crate) fn link_provider(
        &self,
        ctx: &RequestContext,
        body: &Value,
        link: bool,
    ) -> Result<Value> {
        let pool = self.pool_of(ctx, body)?;
        let source = &body[if link { "SourceUser" } else { "User" }];
        let provider = required(source, "ProviderName")?;
        let subject = required(source, "ProviderAttributeValue")?;
        let kind = pool.settings["_identityProviders"][provider]["ProviderType"].clone();
        if kind.is_null() {
            return Err(no_provider(provider));
        }
        let identities = |u: &mcle_engine_directory::User| -> Vec<Value> {
            u.attributes
                .get("identities")
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default()
        };
        let same = |i: &Value| i["providerName"] == provider && i["userId"] == subject;
        let linked = self
            .dir
            .users(&ctx.sandbox, &pool.id)
            .into_iter()
            .find(|u| identities(u).iter().any(same));
        let mut user = if link {
            if linked.is_some() {
                return Err(invalid(
                    "SourceUser is already linked to a user of this pool.",
                ));
            }
            let username = required(&body["DestinationUser"], "ProviderAttributeValue")?;
            self.find_user(ctx, &pool, username)
                .ok_or_else(crate::no_such_user)?
        } else {
            linked.ok_or_else(crate::no_such_user)?
        };
        let mut list = identities(&user);
        if link {
            list.push(json!({
                "providerName": provider, "providerType": kind, "userId": subject,
                "primary": false, "dateCreated": self.dir.now() * 1000,
            }));
        } else {
            list.retain(|i| !same(i));
        }
        if list.is_empty() {
            user.attributes.remove("identities");
        } else {
            user.attributes
                .insert("identities".into(), Value::Array(list).to_string());
        }
        user.updated = self.dir.now();
        self.save(ctx, &pool, &user)?;
        Ok(json!({}))
    }

    pub(crate) fn set_ui(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        only(body, &["UserPoolId", "ClientId", "CSS"])?;
        let mut pool = self.pool_of(ctx, body)?;
        let client = body["ClientId"].as_str().unwrap_or("ALL").to_string();
        let now = self.dir.now();
        let record = json!({
            "UserPoolId": pool.id, "ClientId": client, "CSS": body["CSS"],
            "CreationDate": now, "LastModifiedDate": now,
        });
        if !pool.settings["_ui"].is_object() {
            pool.settings["_ui"] = json!({});
        }
        pool.settings["_ui"][&client] = record.clone();
        self.store_pool(ctx, &mut pool)?;
        Ok(json!({"UICustomization": record}))
    }

    pub(crate) fn get_ui(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let pool = self.pool_of(ctx, body)?;
        let client = body["ClientId"].as_str().unwrap_or("ALL");
        let ui = [client, "ALL"]
            .iter()
            .map(|c| &pool.settings["_ui"][c])
            .find(|v| !v.is_null())
            .cloned()
            .unwrap_or_else(|| json!({"UserPoolId": pool.id, "ClientId": client}));
        Ok(json!({"UICustomization": ui}))
    }

    /// The pool a tagging ARN names.
    fn tagged(&self, ctx: &RequestContext, body: &Value) -> Result<Pool> {
        let arn = required(body, "ResourceArn")?;
        let id = arn
            .split_once(":userpool/")
            .map(|(_, id)| id)
            .ok_or_else(|| invalid("Invalid ResourceArn"))?;
        self.pool(ctx, id)
    }

    pub(crate) fn tags(&self, ctx: &RequestContext, body: &Value, op: &str) -> Result<Value> {
        let mut pool = self.tagged(ctx, body)?;
        let mut tags: Map<String, Value> = pool.settings["UserPoolTags"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        match op {
            "ListTagsForResource" => return Ok(json!({"Tags": tags})),
            "TagResource" => tags.extend(
                body["Tags"]
                    .as_object()
                    .cloned()
                    .ok_or_else(|| invalid("Tags is required"))?,
            ),
            _ => {
                for k in body["TagKeys"].as_array().into_iter().flatten() {
                    tags.remove(k.as_str().unwrap_or_default());
                }
            }
        }
        pool.settings["UserPoolTags"] = Value::Object(tags);
        self.store_pool(ctx, &mut pool)?;
        Ok(json!({}))
    }

    pub(crate) async fn attribute_code(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let (pool, user, claims) = self.token_user(ctx, body)?;
        let name = required(body, "AttributeName")?;
        if !matches!(name, "email" | "phone_number") {
            return Err(invalid("Only email and phone_number can be verified"));
        }
        let to = user
            .attributes
            .get(name)
            .ok_or_else(|| invalid(format!("User has no {name} attribute")))?;
        let client = claims["client_id"].as_str().unwrap_or_default();
        let details = self
            .send_code(
                ctx,
                &pool,
                client,
                &user,
                (name, to),
                (
                    &format!("verify:{name}"),
                    "CustomMessage_VerifyUserAttribute",
                    users::CONFIRM_TTL,
                ),
            )
            .await?;
        Ok(json!({"CodeDeliveryDetails": details}))
    }

    pub(crate) fn verify_attribute(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let (pool, mut user, _) = self.token_user(ctx, body)?;
        let name = required(body, "AttributeName")?;
        self.dir
            .redeem_code(
                &ctx.sandbox,
                &pool.id,
                &user.username,
                &format!("verify:{name}"),
                required(body, "Code")?,
            )
            .map_err(cognito_error)?;
        user.attributes
            .insert(format!("{name}_verified"), "true".into());
        user.updated = self.dir.now();
        self.save(ctx, &pool, &user)?;
        Ok(json!({}))
    }
}
