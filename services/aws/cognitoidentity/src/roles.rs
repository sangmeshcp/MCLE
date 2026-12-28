//! Which role of the pool a signed-in identity gets.

use crate::{invalid, not_authorized, Login, Pool, Result};
use serde_json::{json, Value};

fn strings(v: &Value) -> Vec<&str> {
    match v {
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        v => v.as_str().into_iter().collect(),
    }
}

/// Checks `RoleMappings` of `SetIdentityPoolRoles`.
pub fn check(mappings: &Value) -> Result<()> {
    let Some(all) = mappings.as_object() else {
        return match mappings.is_null() {
            true => Ok(()),
            false => Err(invalid("Invalid RoleMappings")),
        };
    };
    for m in all.values() {
        match m["Type"].as_str() {
            Some("Token") => {}
            Some("Rules") => {
                let rules = m["RulesConfiguration"]["Rules"]
                    .as_array()
                    .filter(|r| !r.is_empty() && r.len() <= 25)
                    .ok_or_else(|| invalid("RulesConfiguration needs 1 to 25 rules"))?;
                if rules.iter().any(|r| {
                    !matches!(
                        r["MatchType"].as_str(),
                        Some("Equals" | "Contains" | "StartsWith" | "NotEqual")
                    ) || ["Claim", "Value", "RoleARN"]
                        .iter()
                        .any(|k| r[k].as_str().is_none_or(str::is_empty))
                }) {
                    return Err(invalid("Invalid mapping rule"));
                }
            }
            _ => return Err(invalid("RoleMappings need Type Token or Rules")),
        }
        if !matches!(
            m["AmbiguousRoleResolution"].as_str(),
            Some("AuthenticatedRole" | "Deny")
        ) {
            return Err(invalid(
                "AmbiguousRoleResolution must be AuthenticatedRole or Deny",
            ));
        }
    }
    Ok(())
}

/// The role a mapping gives these claims, `None` when it cannot tell.
fn mapped(mapping: &Value, claims: &Value, wanted: Option<&str>) -> Result<Option<String>> {
    let allowed: Vec<&str> = match mapping["Type"].as_str() {
        Some("Token") => strings(&claims["cognito:roles"]),
        _ => mapping["RulesConfiguration"]["Rules"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| {
                let claim = r["Claim"].as_str().unwrap_or_default();
                let want = r["Value"].as_str().unwrap_or_default();
                let found = match &claims[claim] {
                    Value::Null => return false,
                    Value::String(s) => s.clone(),
                    v => v.to_string(),
                };
                match r["MatchType"].as_str() {
                    Some("Equals") => found == want,
                    Some("Contains") => found.contains(want),
                    Some("StartsWith") => found.starts_with(want),
                    _ => found != want,
                }
            })
            .filter_map(|r| r["RoleARN"].as_str())
            .collect(),
    };
    if let Some(wanted) = wanted {
        return allowed
            .contains(&wanted)
            .then(|| Some(wanted.to_string()))
            .ok_or_else(|| not_authorized("The CustomRoleArn is not allowed for this identity."));
    }
    let preferred = match mapping["Type"].as_str() {
        Some("Token") => claims["cognito:preferred_role"]
            .as_str()
            .or_else(|| (allowed.len() == 1).then(|| allowed[0])),
        // Rules are tried in order.
        _ => allowed.first().copied(),
    };
    Ok(preferred.map(str::to_string))
}

/// The role for an authenticated identity signed in with `logins`.
pub fn authenticated_role(
    pool: &Pool,
    logins: &[(&String, &Login)],
    wanted: Option<&str>,
) -> Result<Value> {
    for (provider, login) in logins {
        let audience = login.claims["aud"].as_str().unwrap_or_default();
        let mapping = &pool.role_mappings[format!("{provider}:{audience}")];
        let mapping = match mapping.is_null() {
            true => &pool.role_mappings[provider.as_str()],
            false => mapping,
        };
        if mapping.is_null() {
            continue;
        }
        return match mapped(mapping, &login.claims, wanted)? {
            Some(role) => Ok(json!(role)),
            None if mapping["AmbiguousRoleResolution"] == "AuthenticatedRole" => {
                Ok(pool.roles["authenticated"].clone())
            }
            None => Err(not_authorized(
                "Ambiguous role mapping rules for this identity.",
            )),
        };
    }
    if wanted.is_some() {
        return Err(invalid("CustomRoleArn needs a role mapping"));
    }
    Ok(pool.roles["authenticated"].clone())
}
