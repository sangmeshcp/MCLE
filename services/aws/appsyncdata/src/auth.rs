//! Who is calling an API, and which of its fields they may use.

use crate::{Api, AppSyncData};
use mcle_engine_graphql::{Schema, Value as Literal};
use mcle_identity::{oidc, shared_signer};
use mcle_runtime::Functions;
use mcle_sdk::{OpInput, RequestContext, Scope};
use serde_json::{json, Map, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    ApiKey,
    Iam,
    Cognito,
    Lambda,
}

pub(crate) struct Caller {
    pub mode: Mode,
    /// Whether `mode` is the API's default authorization.
    pub primary: bool,
    /// `ctx.identity`.
    pub identity: Value,
    pub groups: Vec<String>,
    /// `Type.field` names a Lambda authorizer denied.
    pub denied: Vec<String>,
}

fn mode_of(name: &str) -> Option<Mode> {
    Some(match name {
        "API_KEY" => Mode::ApiKey,
        "AWS_IAM" => Mode::Iam,
        "AMAZON_COGNITO_USER_POOLS" => Mode::Cognito,
        "AWS_LAMBDA" => Mode::Lambda,
        _ => return None,
    })
}

/// The configured modes with their settings, the default one first.
fn providers(api: &Api) -> Vec<(Mode, &Value)> {
    let more = api.record["additionalAuthenticationProviders"]
        .as_array()
        .into_iter()
        .flatten();
    std::iter::once(&api.record)
        .chain(more)
        .filter_map(|p| Some((mode_of(p["authenticationType"].as_str()?)?, p)))
        .collect()
}

fn source_ip(input: &OpInput) -> String {
    input
        .header("x-forwarded-for")
        .and_then(|v| v.split(',').next())
        .map_or("127.0.0.1", str::trim)
        .to_string()
}

impl AppSyncData {
    fn api_key(&self, ctx: &RequestContext, api: &Api, given: &str) -> bool {
        let now = self.host.clock.now().unix_timestamp();
        self.records
            .keys
            .get(&ctx.sandbox, &format!("{}/{given}", api.key))
            .is_some_and(|k| k["expires"].as_i64().is_some_and(|e| e > now))
    }

    fn cognito(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        config: &Value,
        token: &str,
    ) -> Option<(Value, Vec<String>)> {
        let config = &config["userPoolConfig"];
        let pool = config["userPoolId"].as_str()?;
        let signer = shared_signer(&mcle_engine_directory::signer_name(&ctx.sandbox, pool))?;
        let payload = token.split('.').nth(1)?;
        let claimed: Value = serde_json::from_slice(
            &base64::Engine::decode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, payload)
                .ok()?,
        )
        .ok()?;
        let issuer = claimed["iss"].as_str()?;
        if !issuer.ends_with(&format!("/{pool}")) {
            return None;
        }
        let mut jwks = Map::new();
        jwks.insert(issuer.to_string(), signer.jwks());
        let now = self.host.clock.now().unix_timestamp();
        let claims = oidc::verify(&jwks, token, now).ok()?;
        claims["exp"].as_i64().filter(|e| *e > now)?;
        if let Some(pattern) = config["appIdClientRegex"]
            .as_str()
            .filter(|p| !p.is_empty())
        {
            let client = claims["client_id"]
                .as_str()
                .or_else(|| claims["aud"].as_str())?;
            let plain = pattern.trim_start_matches('^').trim_end_matches('$');
            if !plain.split('|').any(|p| p == client) {
                return None;
            }
        }
        let groups: Vec<String> = claims["cognito:groups"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|g| g.as_str().map(String::from))
            .collect();
        let username = claims["cognito:username"]
            .as_str()
            .or_else(|| claims["username"].as_str());
        let identity = json!({
            "sub": claims["sub"],
            "issuer": issuer,
            "username": username,
            "claims": claims,
            "sourceIp": [source_ip(input)],
            "defaultAuthStrategy": config["defaultAction"],
            "groups": (!groups.is_empty()).then_some(&groups),
        });
        Some((identity, groups))
    }

    #[allow(clippy::too_many_arguments)]
    async fn lambda(
        &self,
        ctx: &RequestContext,
        api: &Api,
        config: &Value,
        token: &str,
        query: &str,
        variables: &Map<String, Value>,
        operation: Option<&str>,
    ) -> Option<(Value, Vec<String>)> {
        let arn = config["lambdaAuthorizerConfig"]["authorizerUri"].as_str()?;
        let event = json!({
            "authorizationToken": token,
            "requestContext": {
                "apiId": api.id,
                "accountId": api.account,
                "requestId": ctx.request_id,
                "queryString": query,
                "operationName": operation,
                "variables": variables,
            },
        });
        let scoped = RequestContext {
            scope: Scope::Aws {
                account: api.account.clone(),
                region: api.region.clone(),
            },
            ..ctx.clone()
        };
        let outcome = Functions::of(&self.host)
            .invoke_target("aws:lambda", &scoped, arn, event.to_string().into())
            .await?;
        if outcome.error.is_some() {
            return None;
        }
        let answer: Value = serde_json::from_slice(&outcome.payload).ok()?;
        if answer["isAuthorized"] != true {
            return None;
        }
        let type_prefix = format!("{}/types/", api.arn());
        let denied = answer["deniedFields"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|f| match f.strip_prefix(&type_prefix) {
                Some(rest) => rest.replacen("/fields/", ".", 1),
                None => f.to_string(),
            })
            .collect();
        let context = answer.get("resolverContext").cloned().unwrap_or(json!({}));
        Some((json!({ "resolverContext": context }), denied))
    }

    /// The caller, by whichever configured mode the request's credentials satisfy.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn authenticate(
        &self,
        ctx: &RequestContext,
        api: &Api,
        input: &OpInput,
        query: &str,
        variables: &Map<String, Value>,
        operation: Option<&str>,
    ) -> Result<Caller, ()> {
        let providers = providers(api);
        let caller = |at: usize, identity: Value, groups, denied| Caller {
            mode: providers[at].0,
            primary: at == 0,
            identity,
            groups,
            denied,
        };
        let configured = |mode: Mode| providers.iter().position(|(m, _)| *m == mode);
        let authorization = input.header("authorization").unwrap_or_default();
        if authorization.starts_with("AWS4-HMAC-SHA256") {
            let at = configured(Mode::Iam).ok_or(())?;
            if ctx.principal.claims["service"] != mcle_cloud_aws::appsync::SIGNING_NAME {
                return Err(());
            }
            let arn = &ctx.principal.id;
            let identity = json!({
                "accountId": ctx.principal.account,
                "userArn": arn,
                "username": arn.rsplit('/').next(),
                "sourceIp": [source_ip(input)],
                "cognitoIdentityPoolId": null,
                "cognitoIdentityId": null,
                "cognitoIdentityAuthType": null,
                "cognitoIdentityAuthProvider": null,
            });
            return Ok(caller(at, identity, vec![], vec![]));
        }
        if let (Some(key), Some(at)) = (input.header("x-api-key"), configured(Mode::ApiKey)) {
            return match self.api_key(ctx, api, key) {
                true => Ok(caller(at, Value::Null, vec![], vec![])),
                false => Err(()),
            };
        }
        if authorization.is_empty() {
            return Err(());
        }
        let token = authorization
            .strip_prefix("Bearer ")
            .unwrap_or(authorization);
        for (at, (mode, config)) in providers.iter().enumerate() {
            if *mode == Mode::Cognito {
                if let Some((identity, groups)) = self.cognito(ctx, input, config, token) {
                    return Ok(caller(at, identity, groups, vec![]));
                }
            }
        }
        let at = configured(Mode::Lambda).ok_or(())?;
        let (identity, denied) = self
            .lambda(
                ctx,
                api,
                providers[at].1,
                authorization,
                query,
                variables,
                operation,
            )
            .await
            .ok_or(())?;
        Ok(caller(at, identity, vec![], denied))
    }
}

/// Whether the schema's directives let `caller` use `field` of `parent`. A field's directives
/// replace its type's; with neither, only the default mode may use it.
pub(crate) fn permits(
    schema: &Schema,
    api: &Api,
    caller: &Caller,
    parent: &str,
    field: &str,
) -> bool {
    if caller
        .denied
        .iter()
        .any(|d| *d == format!("{parent}.{field}"))
    {
        return false;
    }
    let Some(def) = schema.get(parent) else {
        return true;
    };
    let auth = |directives: &[mcle_engine_graphql::Directive]| {
        directives
            .iter()
            .filter_map(|d| {
                let mode = match d.name.as_str() {
                    "aws_api_key" => Mode::ApiKey,
                    "aws_iam" => Mode::Iam,
                    "aws_cognito_user_pools" | "aws_auth" => Mode::Cognito,
                    "aws_lambda" => Mode::Lambda,
                    _ => return None,
                };
                let groups: Option<Vec<String>> = match d.arg("cognito_groups") {
                    Some(Literal::List(l)) => Some(
                        l.iter()
                            .filter_map(|v| match v {
                                Literal::String(s) => Some(s.clone()),
                                _ => None,
                            })
                            .collect(),
                    ),
                    Some(Literal::String(s)) => Some(vec![s.clone()]),
                    _ => None,
                };
                Some((mode, groups))
            })
            .collect::<Vec<_>>()
    };
    let mut rules = def
        .field(field)
        .map(|f| auth(&f.directives))
        .unwrap_or_default();
    if rules.is_empty() {
        rules = auth(&def.directives);
    }
    if rules.is_empty() {
        let closed =
            caller.mode == Mode::Cognito && api.record["userPoolConfig"]["defaultAction"] == "DENY";
        return caller.primary && !closed;
    }
    rules.iter().any(|(mode, groups)| {
        *mode == caller.mode
            && groups
                .as_ref()
                .is_none_or(|g| g.iter().any(|g| caller.groups.contains(g)))
    })
}
