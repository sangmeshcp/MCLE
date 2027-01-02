//! Identity sources (Cognito user pools), authorization with their tokens, and policy store
//! aliases.

use crate::cedar::{Entities, Entity, Uid, Value as Cedar};
use crate::{invalid, missing, page, pick, text, Avp, Place};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use mcle_engine_directory::{signer_name, Directory};
use mcle_identity::{oidc, shared_signer};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::CloudError;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

pub(crate) const ALIAS_PREFIX: &str = "policy-store-alias/";

fn conflict(message: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::Conflict, message).with_code("ConflictException")
}

/// The Cognito settings of a `configuration` or `updateConfiguration`.
fn cognito(configuration: &Value) -> Result<(Value, String), CloudError> {
    if !configuration["openIdConnectConfiguration"].is_null() {
        return Err(invalid(
            "MCLE verifies Cognito user pool tokens only: it does not fetch the keys of other providers",
        ));
    }
    let settings = &configuration["cognitoUserPoolConfiguration"];
    let arn = text(&settings["userPoolArn"]);
    let pool = arn
        .strip_prefix("arn:aws:cognito-idp:")
        .and_then(|a| a.split_once(":userpool/"))
        .map(|(_, pool)| pool.to_string())
        .filter(|p| !p.is_empty())
        .ok_or_else(|| invalid("userPoolArn is not a Cognito user pool ARN"))?;
    let mut out = json!({
        "userPoolArn": arn,
        "clientIds": settings["clientIds"].as_array().cloned().unwrap_or_default(),
    });
    let group = &settings["groupConfiguration"]["groupEntityType"];
    if !group.is_null() {
        out["groupConfiguration"] = json!({ "groupEntityType": group });
    }
    Ok((out, pool))
}

/// A claim as a Cedar value; Cedar has no null and no fractions.
fn claim(v: &Value) -> Option<Cedar> {
    Some(match v {
        Value::Bool(b) => Cedar::Bool(*b),
        Value::Number(n) => Cedar::Long(n.as_i64()?),
        Value::String(s) => Cedar::String(s.clone()),
        Value::Array(a) => Cedar::Set(a.iter().filter_map(claim).collect()),
        Value::Object(o) => Cedar::Record(claims_of(o)),
        Value::Null => return None,
    })
}

fn claims_of(map: &Map<String, Value>) -> BTreeMap<String, Cedar> {
    map.iter()
        .filter(|(k, _)| *k != "cognito:groups")
        .filter_map(|(k, v)| Some((k.clone(), claim(v)?)))
        .collect()
}

/// What a request's tokens say: who is asking, with which attributes and groups.
pub(crate) struct Bearer {
    pub principal: Uid,
    entity: Entity,
    groups: Vec<Uid>,
    /// `context.token`, the claims of the access token.
    pub token: Option<Cedar>,
}

impl Bearer {
    /// Adds the principal and its groups to the request's own entities.
    pub fn add_to(&self, entities: &mut Entities) -> Result<(), CloudError> {
        if entities.contains_key(&self.principal) {
            return Err(invalid(
                "The entities cannot include the principal that the token names",
            ));
        }
        for group in &self.groups {
            entities.entry(group.clone()).or_default();
        }
        entities.insert(self.principal.clone(), self.entity.clone());
        Ok(())
    }
}

impl Avp {
    fn source(&self, place: &Place, b: &Value) -> Result<(String, Value), CloudError> {
        let (store, _) = self.store(place, &b["policyStoreId"])?;
        let id = text(&b["identitySourceId"]);
        let key = format!("{store}/{id}");
        match self.sources.get(&place.sb, &key) {
            Some(r) if !id.is_empty() => Ok((key, r)),
            _ => Err(missing("Identity source", id)),
        }
    }

    fn sources_of(&self, place: &Place, store: &str) -> Vec<(String, Value)> {
        self.sources.list(&place.sb, &format!("{store}/"))
    }

    fn check_pool(&self, place: &Place, pool: &str) -> Result<(), CloudError> {
        Directory::new(&self.host)
            .pool(&place.sb, pool)
            .map(|_| ())
            .map_err(|_| missing("User pool", pool))
    }

    pub(crate) fn create_source(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let (settings, pool) = cognito(&b["configuration"])?;
        let _guard = self.lock();
        let (store, record) = self.store(place, &b["policyStoreId"])?;
        self.check_pool(place, &pool)?;
        let principal = match b["principalEntityType"].as_str() {
            Some(t) if !t.is_empty() => t.to_string(),
            _ => match self.schema(&record)?.map(|s| s.namespaces) {
                Some(ns) if ns.len() == 1 && !ns[0].is_empty() => format!("{}::User", ns[0]),
                _ => "User".into(),
            },
        };
        let existing = self.sources_of(place, &store);
        let token = text(&b["clientToken"]);
        let id = self.new_id();
        let now = self.now();
        let out = match existing.first() {
            Some((_, s))
                if !token.is_empty()
                    && s["_token"] == token
                    && s["_settings"] == settings
                    && s["principalEntityType"] == principal =>
            {
                s.clone()
            }
            Some(_) => return Err(conflict("A policy store has at most one identity source")),
            None => {
                let source = json!({
                    "identitySourceId": id,
                    "policyStoreId": record["policyStoreId"],
                    "principalEntityType": principal,
                    "createdDate": now, "lastUpdatedDate": now,
                    "_settings": settings, "_pool": pool, "_token": token,
                });
                self.sources
                    .put(&place.sb, &format!("{store}/{id}"), &source)?;
                source
            }
        };
        Ok(pick(
            &out,
            &[
                "identitySourceId",
                "policyStoreId",
                "createdDate",
                "lastUpdatedDate",
            ],
        ))
    }

    fn source_view(source: &Value) -> Value {
        let mut out = pick(
            source,
            &[
                "identitySourceId",
                "policyStoreId",
                "principalEntityType",
                "createdDate",
                "lastUpdatedDate",
            ],
        );
        let settings = &source["_settings"];
        let arn = text(&settings["userPoolArn"]);
        let region = arn.split(':').nth(3).unwrap_or_default();
        let url = format!(
            "https://cognito-idp.{region}.amazonaws.com/{}",
            text(&source["_pool"])
        );
        out["configuration"] = json!({ "cognitoUserPoolConfiguration": {
            "userPoolArn": arn,
            "clientIds": settings["clientIds"],
            "issuer": url,
        }});
        if !settings["groupConfiguration"].is_null() {
            out["configuration"]["cognitoUserPoolConfiguration"]["groupConfiguration"] =
                settings["groupConfiguration"].clone();
        }
        out["details"] = json!({
            "userPoolArn": arn,
            "clientIds": settings["clientIds"],
            "openIdIssuer": "COGNITO",
            "discoveryUrl": format!("{url}/.well-known/openid-configuration"),
        });
        out
    }

    pub(crate) fn get_source(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let (_, source) = self.source(place, b)?;
        Ok(Self::source_view(&source))
    }

    pub(crate) fn list_sources(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let (store, _) = self.store(place, &b["policyStoreId"])?;
        let wanted: Vec<&str> = b["filters"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f["principalEntityType"].as_str())
            .collect();
        let items = self
            .sources_of(place, &store)
            .into_iter()
            .filter(|(_, s)| wanted.iter().all(|w| s["principalEntityType"] == *w))
            .map(|(k, s)| (k, Self::source_view(&s)))
            .collect();
        page(b, "identitySources", items)
    }

    pub(crate) fn update_source(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let (settings, pool) = cognito(&b["updateConfiguration"])?;
        let _guard = self.lock();
        let (key, mut source) = self.source(place, b)?;
        self.check_pool(place, &pool)?;
        source["_settings"] = settings;
        source["_pool"] = json!(pool);
        if let Some(t) = b["principalEntityType"].as_str().filter(|t| !t.is_empty()) {
            source["principalEntityType"] = json!(t);
        }
        source["lastUpdatedDate"] = json!(self.now());
        self.sources.put(&place.sb, &key, &source)?;
        Ok(pick(
            &source,
            &[
                "identitySourceId",
                "policyStoreId",
                "createdDate",
                "lastUpdatedDate",
            ],
        ))
    }

    pub(crate) fn delete_source(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (key, _) = self.source(place, b)?;
        self.sources.delete(&place.sb, &key);
        Ok(json!({}))
    }

    /// The claims of a token of `pool`: its signature, expiry, use and client checked.
    fn verified(
        &self,
        place: &Place,
        source: &Value,
        token: &str,
        usage: &str,
    ) -> Result<Value, CloudError> {
        let bad = |why: &str| invalid(format!("Invalid {usage} token: {why}"));
        let pool = text(&source["_pool"]);
        let signer = shared_signer(&signer_name(&place.sb, pool))
            .ok_or_else(|| bad("its signature cannot be checked"))?;
        let issuer = token
            .split('.')
            .nth(1)
            .and_then(|p| URL_SAFE_NO_PAD.decode(p).ok())
            .and_then(|p| serde_json::from_slice::<Value>(&p).ok())
            .and_then(|p| p["iss"].as_str().map(str::to_string))
            .filter(|i| i.ends_with(&format!("/{pool}")))
            .ok_or_else(|| bad("it is not from the identity source"))?;
        let mut keys = Map::new();
        keys.insert(issuer, signer.jwks());
        let now = self.host.clock.now().unix_timestamp();
        let claims = oidc::verify(&keys, token, now).map_err(|_| bad("it does not verify"))?;
        if !claims["exp"].as_i64().is_some_and(|e| e > now) {
            return Err(bad("it has expired"));
        }
        if claims["token_use"] != usage {
            return Err(bad("it is the other kind of token"));
        }
        let client = if usage == "id" { "aud" } else { "client_id" };
        let allowed = source["_settings"]["clientIds"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if !allowed.is_empty() && !allowed.contains(&claims[client]) {
            return Err(bad("its client is not one the identity source accepts"));
        }
        Ok(claims)
    }

    /// Reads `identityToken` and `accessToken` through the store's identity source.
    pub(crate) fn bearer(&self, place: &Place, b: &Value) -> Result<Bearer, CloudError> {
        let (store, _) = self.store(place, &b["policyStoreId"])?;
        let (_, source) = self
            .sources_of(place, &store)
            .into_iter()
            .next()
            .ok_or_else(|| invalid("The policy store has no identity source"))?;
        let token = |member: &str, usage: &str| {
            b[member]
                .as_str()
                .map(|t| self.verified(place, &source, t, usage))
                .transpose()
        };
        let id = token("identityToken", "id")?;
        let access = token("accessToken", "access")?;
        let claims = id
            .as_ref()
            .or(access.as_ref())
            .ok_or_else(|| invalid("identityToken or accessToken is required"))?;
        if let (Some(id), Some(access)) = (&id, &access) {
            if id["sub"] != access["sub"] {
                return Err(invalid("The two tokens are of different users"));
            }
        }
        let pool = text(&source["_pool"]);
        let principal = Uid {
            ty: text(&source["principalEntityType"]).into(),
            id: format!("{pool}|{}", text(&claims["sub"])),
        };
        let mut entity = Entity::default();
        if let Some(map) = id.as_ref().and_then(Value::as_object) {
            entity.attributes = claims_of(map);
        }
        let mut groups = Vec::new();
        if let Some(ty) = source["_settings"]["groupConfiguration"]["groupEntityType"].as_str() {
            for group in claims["cognito:groups"].as_array().into_iter().flatten() {
                let uid = Uid {
                    ty: ty.into(),
                    id: format!("{pool}|{}", text(group)),
                };
                entity.parents.insert(uid.clone());
                groups.push(uid);
            }
        }
        Ok(Bearer {
            principal,
            entity,
            groups,
            token: access.as_ref().and_then(claim),
        })
    }

    // Aliases are keyed `{account}/{region}/{aliasName}`.

    /// The store an alias stands for, for requests that name a store by it.
    pub(crate) fn aliased(&self, place: &Place, name: &str) -> Result<String, CloudError> {
        self.aliases
            .get(&place.sb, &place.key(name))
            .filter(|a| a["state"] == "Active")
            .map(|a| text(&a["policyStoreId"]).to_string())
            .ok_or_else(|| missing("Policy store alias", name))
    }

    fn alias_name(b: &Value) -> Result<&str, CloudError> {
        let name = text(&b["aliasName"]);
        let rest = name.strip_prefix(ALIAS_PREFIX).unwrap_or_default();
        let ok = !rest.is_empty()
            && name.len() <= 150
            && rest
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-/_".contains(c));
        ok.then_some(name)
            .ok_or_else(|| invalid(format!("aliasName must start with {ALIAS_PREFIX}")))
    }

    pub(crate) fn create_alias(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let name = Self::alias_name(b)?;
        let _guard = self.lock();
        let (_, store) = self.store(place, &b["policyStoreId"])?;
        let key = place.key(name);
        let record = match self.aliases.get(&place.sb, &key) {
            Some(a) if a["state"] == "Active" && a["policyStoreId"] == store["policyStoreId"] => a,
            Some(_) => return Err(conflict(format!("The alias {name} is in use"))),
            None => {
                let record = json!({
                    "aliasName": name,
                    "policyStoreId": store["policyStoreId"],
                    "aliasArn": format!(
                        "arn:aws:verifiedpermissions:{}:{}:{name}",
                        place.region, place.account
                    ),
                    "createdAt": self.now(),
                    "state": "Active",
                });
                self.aliases.put(&place.sb, &key, &record)?;
                record
            }
        };
        Ok(pick(
            &record,
            &["aliasName", "policyStoreId", "aliasArn", "createdAt"],
        ))
    }

    pub(crate) fn get_alias(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let name = text(&b["aliasName"]);
        self.aliases
            .get(&place.sb, &place.key(name))
            .ok_or_else(|| missing("Policy store alias", name))
    }

    pub(crate) fn list_aliases(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let store = b["filter"]["policyStoreId"].as_str();
        let items = self
            .aliases
            .list(&place.sb, &place.key(""))
            .into_iter()
            .filter(|(_, a)| store.is_none_or(|s| a["policyStoreId"] == s))
            .collect();
        page(b, "policyStoreAliases", items)
    }

    pub(crate) fn delete_alias(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let name = Self::alias_name(b)?;
        let hard = match b["deletionMode"].as_str().unwrap_or("SoftDelete") {
            "SoftDelete" => false,
            "HardDelete" => true,
            _ => return Err(invalid("deletionMode must be SoftDelete or HardDelete")),
        };
        let _guard = self.lock();
        let key = place.key(name);
        if hard {
            self.aliases.delete(&place.sb, &key);
        } else if let Some(mut record) = self.aliases.get(&place.sb, &key) {
            record["state"] = json!("PendingDeletion");
            self.aliases.put(&place.sb, &key, &record)?;
        }
        Ok(json!({}))
    }
}
