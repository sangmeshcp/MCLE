#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_aws::targets;
use mcle_cloud_aws::{federation, keys, mfa, query, sessions};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::Body;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const XMLNS: &str = "https://sts.amazonaws.com/doc/2011-06-15/";

pub struct Sts {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Sts { host: host.clone() })
}

fn account(ctx: &RequestContext) -> String {
    match &ctx.scope {
        Scope::Aws { account, .. } => account.clone(),
        _ => "000000000000".into(),
    }
}

fn signer(issuer: &str) -> Result<Arc<mcle_identity::RsaSigner>, CloudError> {
    mcle_identity::shared_signer(&federation::signer_name(issuer))
        .ok_or_else(|| CloudError::internal("no signing key"))
}

/// Discovery documents are JSON, whatever the protocol of the service's operations.
fn document(status: u16, value: &Value) -> OpOutput {
    OpOutput {
        status,
        headers: vec![],
        body: Body::Text {
            content_type: "application/json".into(),
            data: value.to_string(),
        },
    }
}

fn validation(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg).with_code("ValidationError")
}

fn duration(input: &OpInput) -> Result<i64, CloudError> {
    match input.body_str("DurationSeconds") {
        None => Ok(3600),
        Some(d) => d
            .parse::<i64>()
            .ok()
            .filter(|d| (900..=43200).contains(d))
            .ok_or_else(|| validation("DurationSeconds must be between 900 and 43200")),
    }
}

// `arn:aws:iam::<acct>:role/<path>/<name>` → (account, name).
fn role_parts(arn: &str) -> Result<(String, String), CloudError> {
    let p: Vec<&str> = arn.splitn(6, ':').collect();
    match (p.get(4), p.get(5).and_then(|r| r.strip_prefix("role/"))) {
        (Some(acct), Some(path)) if p.first() == Some(&"arn") => Ok((
            acct.to_string(),
            path.rsplit('/').next().unwrap_or(path).to_string(),
        )),
        _ => Err(validation(format!("{arn} is invalid"))),
    }
}

/// The role a session is of, as `sub` names it; other principals name themselves.
fn subject(arn: &str) -> String {
    let parts: Vec<&str> = arn.splitn(6, ':').collect();
    match parts.get(5).and_then(|r| r.strip_prefix("assumed-role/")) {
        Some(session) => {
            let role = session.rsplit_once('/').map_or(session, |(r, _)| r);
            format!("arn:{}:iam::{}:role/{role}", parts[1], parts[4])
        }
        None => arn.to_string(),
    }
}

fn credentials(s: &sessions::Session) -> Value {
    json!({
        "AccessKeyId": s.access_key_id,
        "SecretAccessKey": s.secret_access_key,
        "SessionToken": s.session_token,
        "Expiration": s.expiration,
    })
}

const SESSION_NAME_CLAIM: &str = "https://aws.amazon.com/role_session_name";

fn valid_session_name(name: &str) -> bool {
    (2..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_+=,.@-".contains(&b))
}

/// Query lists arrive as an array, or as a single object when they have one member.
fn list(v: &Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a.clone(),
        Value::Object(o) if o.contains_key("member") => list(&o["member"]),
        Value::Null => vec![],
        other => vec![other.clone()],
    }
}

impl Sts {
    fn caller_session(&self, ctx: &RequestContext) -> Option<sessions::Session> {
        let key = ctx.principal.access_key.as_deref()?;
        sessions::lookup(&self.host, key)
    }

    fn web_identity_token(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let audiences: Vec<&str> = input.body["Audience"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if audiences.is_empty() || audiences.len() > 10 {
            return Err(validation("Audience takes 1 to 10 values"));
        }
        match input.body_str("SigningAlgorithm") {
            Some("RS256") => {}
            Some("ES384") => return Err(validation("MCLE signs these tokens with RS256 only")),
            _ => return Err(validation("SigningAlgorithm must be RS256 or ES384")),
        }
        for (member, plain) in [("TokenType", "AWSIdentity"), ("SubjectMode", "AWSIdentity")] {
            if input.body_str(member).is_some_and(|v| v != plain) {
                return Err(validation(format!("MCLE supports {member} {plain} only")));
            }
        }
        if input.body_str("Scope").is_some() {
            return Err(validation("MCLE does not support Scope"));
        }
        let seconds = match input.body_str("DurationSeconds") {
            None => 300,
            Some(d) => d
                .parse::<i64>()
                .ok()
                .filter(|d| (60..=3600).contains(d))
                .ok_or_else(|| validation("DurationSeconds must be between 60 and 3600"))?,
        };
        let account = account(ctx);
        let issuer = federation::of(&self.host, &ctx.sandbox, &account)
            .filter(|i| i.enabled)
            .ok_or_else(|| {
                CloudError::new(
                    ErrorKind::AccessDenied,
                    "Outbound web identity federation is not enabled for this account",
                )
                .with_code("OutboundWebIdentityFederationDisabledException")
                .with_status(403)
            })?;
        let now = self.host.clock.now();
        let expires = (now + time::Duration::seconds(seconds))
            .replace_nanosecond(0)
            .unwrap_or(now);
        let session = self.caller_session(ctx);
        let outlives = session.as_ref().is_some_and(|s| {
            OffsetDateTime::parse(&s.expiration, &Rfc3339).is_ok_and(|end| expires > end)
        });
        if outlives {
            return Err(CloudError::new(
                ErrorKind::AccessDenied,
                "The token cannot outlast the credentials that ask for it",
            )
            .with_code("SessionDurationEscalationException")
            .with_status(403));
        }
        let tags: serde_json::Map<String, Value> = input.body["Tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| Some((t["Key"].as_str()?.to_string(), t["Value"].clone())))
            .collect();
        let subject = session
            .and_then(|s| s.role_arn)
            .unwrap_or_else(|| subject(&ctx.principal.id));
        let region = match &ctx.scope {
            Scope::Aws { region, .. } => region.clone(),
            _ => String::new(),
        };
        let mut claims = json!({
            "iss": federation::url(&ctx.public_base_url, &issuer.id),
            "sub": subject,
            "aud": if audiences.len() == 1 { json!(audiences[0]) } else { json!(audiences) },
            "iat": now.unix_timestamp(),
            "exp": expires.unix_timestamp(),
            "jti": self.host.ids.uuid().to_string(),
            "https://sts.amazonaws.com/": {"aws_account": account, "source_region": region},
        });
        if !tags.is_empty() {
            claims["https://sts.amazonaws.com/"]["request_tags"] = Value::Object(tags);
        }
        let token = signer(&issuer.id)?.sign(&claims);
        Ok(json!({
            "WebIdentityToken": token,
            "Expiration": expires.format(&Rfc3339).unwrap_or_default(),
        }))
    }

    /// The discovery documents a verifier of the tokens reads.
    fn issuer_document(
        &self,
        ctx: &RequestContext,
        keys: bool,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let Some(id) = input
            .param("issuerId")
            .filter(|id| federation::exists(&self.host, id))
        else {
            return Ok(document(404, &json!({"error": "not_found"})));
        };
        if keys {
            return Ok(document(200, &signer(id)?.jwks()));
        }
        let issuer = federation::url(&ctx.public_base_url, id);
        let config = json!({
            "jwks_uri": format!("{issuer}/.well-known/jwks.json"),
            "issuer": issuer,
            "response_types_supported": ["id_token"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256"],
        });
        Ok(document(200, &config))
    }

    /// Whether the request carried an MFA code, which must then be that of a device assigned to
    /// the calling user.
    fn check_mfa(&self, ctx: &RequestContext, input: &OpInput) -> Result<bool, CloudError> {
        let (serial, code) = match (input.body_str("SerialNumber"), input.body_str("TokenCode")) {
            (None, None) => return Ok(false),
            (Some(s), Some(c)) => (s, c),
            _ => {
                return Err(validation(
                    "SerialNumber and TokenCode must be given together",
                ))
            }
        };
        let caller = ctx.principal.claims["user_id"].as_str();
        if mfa::accepts(
            &self.host,
            &ctx.sandbox,
            &account(ctx),
            serial,
            code,
            caller,
        ) {
            return Ok(true);
        }
        Err(CloudError::new(
            ErrorKind::AccessDenied,
            "MultiFactorAuthentication failed with invalid MFA one time pass code.",
        )
        .with_code("AccessDenied"))
    }

    fn federation_token(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        if self.caller_session(ctx).is_some() {
            return Err(CloudError::new(
                ErrorKind::AccessDenied,
                "Cannot call GetFederationToken with session credentials",
            )
            .with_code("AccessDenied"));
        }
        let name = input.body_str("Name").unwrap_or_default();
        if !(2..=32).contains(&name.len()) || !valid_session_name(name) {
            return Err(validation("Name must be 2 to 32 characters of [\\w+=,.@-]"));
        }
        let acct = account(ctx);
        let root = ctx.principal.id.ends_with(":root") || !ctx.principal.id.contains(":user/");
        let seconds = match input.body_str("DurationSeconds") {
            None => 43_200,
            Some(d) => d
                .parse::<i64>()
                .ok()
                .filter(|d| (900..=129_600).contains(d))
                .ok_or_else(|| validation("DurationSeconds must be between 900 and 129600"))?,
        };
        let seconds = if root { seconds.min(3600) } else { seconds };
        let policy = input.body_str("Policy").map(str::to_string);
        if policy
            .as_deref()
            .is_some_and(|p| serde_json::from_str::<Value>(p).is_err())
        {
            return Err(
                CloudError::invalid("The policy is not in the valid JSON format.")
                    .with_code("MalformedPolicyDocument"),
            );
        }
        let arn = format!("arn:aws:sts::{acct}:federated-user/{name}");
        let id = format!("{acct}:{name}");
        let mut s = sessions::mint(&self.host, &acct, &arn, &id, seconds);
        s.policy = policy;
        s.policy_arns = list(&input.body["PolicyArns"])
            .iter()
            .filter_map(|p| p["arn"].as_str().or(p.as_str()).map(str::to_string))
            .collect();
        s.tags = list(&input.body["Tags"])
            .iter()
            .filter_map(|t| Some((t["Key"].as_str()?.into(), t["Value"].as_str()?.into())))
            .collect();
        s.parent = Some(ctx.principal.id.clone());
        sessions::save(&self.host, &s);
        Ok(json!({
            "Credentials": credentials(&s),
            "FederatedUser": {"FederatedUserId": id, "Arn": arn},
        }))
    }

    fn assume(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        web_identity: bool,
    ) -> Result<Value, CloudError> {
        let role_arn = input
            .body_str("RoleArn")
            .ok_or_else(|| validation("RoleArn is required"))?;
        let claims = if web_identity {
            let token = input
                .body_str("WebIdentityToken")
                .ok_or_else(|| validation("WebIdentityToken is required"))?;
            Some(
                mcle_identity::federated_claims(token, self.host.clock.now().unix_timestamp())
                    .map_err(|_| {
                        CloudError::invalid(
                            "The web identity token that was passed could not be validated by AWS.",
                        )
                        .with_code("InvalidIdentityToken")
                    })?,
            )
        } else {
            None
        };
        let session = match input.body_str("RoleSessionName") {
            Some(name) => name,
            None => {
                let name = claims
                    .as_ref()
                    .and_then(|c| c[SESSION_NAME_CLAIM].as_str())
                    .ok_or_else(|| validation("RoleSessionName is required"))?;
                if !valid_session_name(name) {
                    return Err(CloudError::invalid(
                        "The web identity token carries an invalid session name.",
                    )
                    .with_code("InvalidIdentityToken"));
                }
                name
            }
        };
        if self.caller_session(ctx).is_some_and(|s| s.parent.is_some()) {
            return Err(CloudError::new(
                ErrorKind::AccessDenied,
                "Federation tokens cannot call AssumeRole",
            )
            .with_code("AccessDenied"));
        }
        let (acct, role) = role_parts(role_arn)?;
        let role_id = format!(
            "AROA{}",
            self.host
                .ids
                .pick_alphabet(17, b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567")
        );
        let arn = format!("arn:aws:sts::{acct}:assumed-role/{role}/{session}");
        let user_id = format!("{role_id}:{session}");
        let mut s = sessions::mint(&self.host, &acct, &arn, &user_id, duration(input)?);
        s.role_arn = Some(role_arn.to_string());
        let caller = self.caller_session(ctx);
        // A code only has to be right: the role's credentials carry no MFA information.
        self.check_mfa(ctx, input)?;
        s.sandbox = caller.and_then(|c| c.sandbox);
        s.policy = input.body_str("Policy").map(str::to_string);
        s.policy_arns = list(&input.body["PolicyArns"])
            .iter()
            .filter_map(|p| p["arn"].as_str().or(p.as_str()).map(str::to_string))
            .collect();
        s.tags = list(&input.body["Tags"])
            .iter()
            .filter_map(|t| Some((t["Key"].as_str()?.into(), t["Value"].as_str()?.into())))
            .collect();
        if let Some(p) = &s.policy {
            if serde_json::from_str::<Value>(p).is_err() {
                return Err(
                    CloudError::invalid("The policy is not in the valid JSON format.")
                        .with_code("MalformedPolicyDocument"),
                );
            }
        }
        sessions::save(&self.host, &s);
        let mut out = json!({
            "Credentials": credentials(&s),
            "AssumedRoleUser": {"AssumedRoleId": user_id, "Arn": arn},
        });
        if let Some(claims) = claims {
            let aud = match &claims["aud"] {
                Value::Array(a) => a.first().cloned().unwrap_or(Value::Null),
                other => other.clone(),
            };
            out["SubjectFromWebIdentityToken"] = claims["sub"].clone();
            out["Audience"] = aud;
            out["Provider"] = claims["iss"].clone();
        }
        Ok(out)
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Sts {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        use gen::op::*;
        if op == JWKS || op == OPENID_CONFIGURATION {
            return self.issuer_document(ctx, op == JWKS, &input);
        }
        let result = match op {
            GET_WEB_IDENTITY_TOKEN => self.web_identity_token(ctx, &input)?,
            GET_CALLER_IDENTITY => {
                let acct = account(ctx);
                let user_id = ctx.principal.claims["user_id"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| acct.clone());
                json!({"UserId": user_id, "Account": acct, "Arn": ctx.principal.id})
            }
            GET_ACCESS_KEY_INFO => {
                let id = input.body_str("AccessKeyId").unwrap_or_default();
                if id.len() < 16 && id.len() != 12 {
                    return Err(CloudError::invalid(format!(
                        "1 validation error detected: Value '{id}' at 'accessKeyId' failed to satisfy constraint: Member must have length greater than or equal to 16"
                    ))
                    .with_code("ValidationError"));
                }
                let known = sessions::lookup(&self.host, id)
                    .map(|s| s.account)
                    .or_else(|| keys::lookup(&self.host, id).map(|k| k.account));
                let numeric = (id.len() == 12 && id.bytes().all(|b| b.is_ascii_digit()))
                    .then(|| id.to_string());
                // Any other key id belongs to the configured account.
                let found = known
                    .or(numeric)
                    .unwrap_or_else(|| self.host.config().aws_account.to_string());
                json!({ "Account": found })
            }
            GET_FEDERATION_TOKEN => self.federation_token(ctx, &input)?,
            ASSUME_ROLE => self.assume(ctx, &input, false)?,
            ASSUME_ROLE_WITH_WEB_IDENTITY => self.assume(ctx, &input, true)?,
            GET_SESSION_TOKEN => {
                let acct = account(ctx);
                let user_id = ctx.principal.claims["user_id"]
                    .as_str()
                    .unwrap_or(&acct)
                    .to_string();
                let mfa = self.check_mfa(ctx, &input)?;
                let mut s = sessions::mint(
                    &self.host,
                    &acct,
                    &ctx.principal.id,
                    &user_id,
                    duration(&input)?,
                );
                // The new credentials are held to whatever the calling ones were.
                let caller = self.caller_session(ctx);
                s.mfa_at = mfa.then(|| self.host.clock.now().unix_timestamp());
                s.sandbox = caller.as_ref().and_then(|c| c.sandbox.clone());
                s.role_arn = caller.and_then(|c| c.role_arn).or_else(|| {
                    let given = &ctx.principal.claims[targets::ROLE_ARN_CLAIM];
                    given.as_str().map(str::to_string)
                });
                sessions::save(&self.host, &s);
                json!({"Credentials": credentials(&s)})
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        };
        Ok(query::render(&ctx.op, XMLNS, &ctx.request_id, &result))
    }
}
