//! The validators of a configuration profile: JSON Schema documents and Lambda functions.

use crate::{bad, resolve, scope, AppConfig, PROFILE};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use mcle_cloud_aws::json_schema::{conforms, unchecked};
use mcle_cloud_aws::targets;
use mcle_sdk::{CloudError, CrudRecord, OpInput, OpOutput, Principal, RequestContext};
use serde_json::{json, Value};

/// Refuses validators that could not be run as written.
pub(crate) fn check(validators: &Value) -> Result<(), CloudError> {
    if validators.is_null() {
        return Ok(());
    }
    let list = validators
        .as_array()
        .filter(|l| l.len() <= 2)
        .ok_or_else(|| bad("Validators is a list of at most two."))?;
    for v in list {
        let content = v["Content"].as_str().unwrap_or_default();
        match v["Type"].as_str() {
            Some("JSON_SCHEMA") => {
                let schema = serde_json::from_str::<Value>(content)
                    .ok()
                    .filter(Value::is_object)
                    .ok_or_else(|| bad("A JSON_SCHEMA validator needs a JSON Schema document."))?;
                if let Some(keyword) = unchecked(&schema) {
                    return Err(bad(format!(
                        "MCLE does not support the JSON Schema keyword {keyword}"
                    )));
                }
            }
            Some("LAMBDA") => {
                if !content.starts_with("arn:aws:lambda:") {
                    return Err(bad("A LAMBDA validator needs a function ARN."));
                }
            }
            _ => return Err(bad("A validator's Type is JSON_SCHEMA or LAMBDA.")),
        }
    }
    Ok(())
}

fn of<'a>(profile: &'a CrudRecord, kind: &'a str) -> impl Iterator<Item = &'a str> {
    profile.body["Validators"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(move |v| v["Type"] == kind)
        .filter_map(|v| v["Content"].as_str())
}

pub(crate) fn check_schemas(profile: &CrudRecord, content: &[u8]) -> Result<(), CloudError> {
    for schema in of(profile, "JSON_SCHEMA") {
        let schema: Value = serde_json::from_str(schema).unwrap_or(Value::Null);
        let valid = serde_json::from_slice::<Value>(content)
            .is_ok_and(|document| conforms(&document, &schema));
        if !valid {
            return Err(bad(
                "The configuration does not match the JSON Schema validator.",
            ));
        }
    }
    Ok(())
}

impl AppConfig {
    /// Runs every validator of `profile` on `content` (base64).
    pub(crate) async fn validate(
        &self,
        ctx: &RequestContext,
        app: &str,
        profile: &CrudRecord,
        version: &str,
        content: &str,
    ) -> Result<(), CloudError> {
        let bytes = B64
            .decode(content)
            .map_err(|_| bad("The configuration is not base64."))?;
        check_schemas(profile, &bytes)?;
        let (account, region) = scope(ctx);
        for function in of(profile, "LAMBDA") {
            let event = json!({
                "applicationId": app,
                "configurationProfileId": profile.name,
                "configurationVersion": version,
                "content": content,
                "uri": profile.body["LocationUri"],
            });
            let who = targets::As {
                sandbox: &ctx.sandbox,
                principal: Principal {
                    cloud: Some(mcle_sdk::CloudId::AWS),
                    id: "appconfig.amazonaws.com".into(),
                    kind: "service".into(),
                    access_key: None,
                    account: Some(account.clone()),
                    region: Some(region.clone()),
                    claims: json!({ "service": "appconfig" }),
                },
                origin: targets::resource_id(function),
                depth: 1,
            };
            let out = targets::invoke(
                &self.host,
                who,
                function,
                targets::lambda_call(function, &event),
            )
            .await
            .map_err(|e| {
                bad(format!(
                    "Validator {function}: {}",
                    targets::error_text(&e).1
                ))
            })?;
            if let Some(why) = targets::undelivered(&out) {
                return Err(bad(format!("Validator {function} failed: {why}")));
            }
        }
        Ok(())
    }

    pub(crate) async fn validate_configuration(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let app = self.app(ctx, input)?;
        let pid = input.param("ConfigurationProfileId").unwrap_or_default();
        let profile = resolve(self.crud(), ctx, PROFILE, &app.id, pid)
            .ok_or_else(|| crate::missing("Configuration profile", pid))?;
        let version = input
            .query("configuration_version")
            .ok_or_else(|| bad("ConfigurationVersion is required."))?;
        let (content, _, _) = self.resolve_content(ctx, &app.name, &profile.body, version)?;
        self.validate(ctx, &app.name, &profile, version, &content)
            .await?;
        Ok(OpOutput::empty(204))
    }
}
