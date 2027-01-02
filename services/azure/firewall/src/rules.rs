//! What a firewall, a policy and a rule collection group must look like.

use crate::{invalid, missing, same, Firewall, FIREWALL, GROUP, POLICY};
use mcle_sdk::{CloudError, RequestContext};
use serde_json::Value;
use std::net::Ipv4Addr;

/// The first address Azure leaves free in a subnet: it reserves the first four.
pub(crate) fn first_usable(prefix: &Value) -> Option<String> {
    let (ip, _) = prefix.as_str()?.split_once('/')?;
    let ip: Ipv4Addr = ip.parse().ok()?;
    Some(Ipv4Addr::from(u32::from(ip).checked_add(4)?).to_string())
}

fn items(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn one_of(value: &Value, allowed: &[&str], what: &str) -> Result<(), CloudError> {
    match value {
        Value::Null => Ok(()),
        // Some clients send an unset choice as an empty string.
        Value::String(s) if s.is_empty() => Ok(()),
        Value::String(s) if allowed.iter().any(|a| a.eq_ignore_ascii_case(s)) => Ok(()),
        _ => Err(invalid(
            "InvalidRequestFormat",
            format!("'{what}' must be one of {}.", allowed.join(", ")),
        )),
    }
}

/// Names are present and unique in a list.
fn names(list: &[Value], what: &str) -> Result<(), CloudError> {
    let mut seen: Vec<String> = Vec::new();
    for item in list {
        let name = item["name"]
            .as_str()
            .filter(|n| !n.is_empty() && !n.contains('/'))
            .ok_or_else(|| invalid("InvalidResourceName", format!("Every {what} needs a name.")))?
            .to_ascii_lowercase();
        if seen.contains(&name) {
            return Err(invalid(
                "InvalidRequestFormat",
                format!("Two items of {what} are named {name}."),
            ));
        }
        seen.push(name);
    }
    Ok(())
}

fn priority(value: &Value) -> Result<i64, CloudError> {
    value
        .as_i64()
        .filter(|p| (100..=65_000).contains(p))
        .ok_or_else(|| {
            invalid(
                "FirewallPolicyRuleCollectionPriorityInvalid",
                "'priority' must be between 100 and 65000.",
            )
        })
}

fn unique_priorities(priorities: &[i64]) -> Result<(), CloudError> {
    let mut sorted = priorities.to_vec();
    sorted.sort_unstable();
    if sorted.windows(2).any(|w| w[0] == w[1]) {
        return Err(invalid(
            "InvalidRequestFormat",
            "Two rule collections share a priority.",
        ));
    }
    Ok(())
}

fn given(rule: &Value, members: &[&str], what: &str) -> Result<(), CloudError> {
    if members.iter().any(|m| !items(&rule[*m]).is_empty()) {
        return Ok(());
    }
    Err(invalid(
        "InvalidRequestFormat",
        format!(
            "Rule '{}' needs {what}: one of {}.",
            rule["name"].as_str().unwrap_or_default(),
            members.join(", ")
        ),
    ))
}

const SOURCES: [&str; 2] = ["sourceAddresses", "sourceIpGroups"];

fn rule(rule: &Value) -> Result<(), CloudError> {
    given(rule, &SOURCES, "a source")?;
    match rule["ruleType"].as_str().unwrap_or_default() {
        "NetworkRule" => {
            given(rule, &["ipProtocols"], "protocols")?;
            for protocol in items(&rule["ipProtocols"]) {
                one_of(protocol, &["TCP", "UDP", "ICMP", "Any"], "ipProtocols")?;
            }
            given(rule, &["destinationPorts"], "destination ports")?;
            given(
                rule,
                &[
                    "destinationAddresses",
                    "destinationIpGroups",
                    "destinationFqdns",
                ],
                "a destination",
            )
        }
        "ApplicationRule" => {
            given(
                rule,
                &[
                    "targetFqdns",
                    "targetUrls",
                    "fqdnTags",
                    "webCategories",
                    "destinationAddresses",
                ],
                "a target",
            )?;
            if !items(&rule["targetFqdns"]).is_empty() || !items(&rule["targetUrls"]).is_empty() {
                given(rule, &["protocols"], "protocols")?;
            }
            for p in items(&rule["protocols"]) {
                one_of(
                    &p["protocolType"],
                    &["Http", "Https", "Mssql"],
                    "protocolType",
                )?;
                if !p["port"].is_null() && p["port"].as_u64().is_none_or(|n| n > 64_000) {
                    return Err(invalid(
                        "InvalidRequestFormat",
                        "'port' must be 0 to 64000.",
                    ));
                }
            }
            Ok(())
        }
        "NatRule" => {
            given(rule, &["ipProtocols"], "protocols")?;
            given(rule, &["destinationPorts"], "destination ports")?;
            given(rule, &["destinationAddresses"], "a destination address")?;
            let translated =
                rule["translatedAddress"].is_string() || rule["translatedFqdn"].is_string();
            if !translated || rule["translatedPort"].as_str().is_none_or(str::is_empty) {
                return Err(invalid(
                    "InvalidRequestFormat",
                    "A NAT rule needs translatedPort and translatedAddress or translatedFqdn.",
                ));
            }
            Ok(())
        }
        other => Err(invalid(
            "InvalidRequestFormat",
            format!("'{other}' is not a rule type."),
        )),
    }
}

fn collection(c: &Value) -> Result<(), CloudError> {
    let nat = match c["ruleCollectionType"].as_str().unwrap_or_default() {
        "FirewallPolicyFilterRuleCollection" => false,
        "FirewallPolicyNatRuleCollection" => true,
        _ => {
            return Err(invalid(
                "InvalidRequestFormat",
                "'ruleCollectionType' is not a rule collection type.",
            ))
        }
    };
    let action = &c["action"]["type"];
    if nat && !same(action, "Dnat") {
        return Err(invalid(
            "InvalidRequestFormat",
            "A NAT collection's action is DNAT.",
        ));
    }
    if !nat && !same(action, "Allow") && !same(action, "Deny") {
        return Err(invalid(
            "InvalidRequestFormat",
            "The action must be Allow or Deny.",
        ));
    }
    let rules = items(&c["rules"]);
    names(rules, "rule")?;
    for r in rules {
        if (r["ruleType"] == "NatRule") != nat {
            return Err(invalid(
                "InvalidRequestFormat",
                "NAT rules belong in NAT collections, and only there.",
            ));
        }
        if r["ruleType"] != rules[0]["ruleType"] {
            return Err(invalid(
                "InvalidRequestFormat",
                "A rule collection cannot mix rule types.",
            ));
        }
        rule(r)?;
    }
    Ok(())
}

impl Firewall {
    pub(crate) fn validate(
        &self,
        ctx: &RequestContext,
        kind: &str,
        id: &str,
        previous: Option<&Value>,
        next: &Value,
    ) -> Result<(), CloudError> {
        if kind != GROUP {
            let location = next["location"]
                .as_str()
                .filter(|l| !l.is_empty())
                .ok_or_else(|| invalid("LocationRequired", "'location' is required."))?;
            let flat = |s: &str| s.to_ascii_lowercase().replace(' ', "");
            if previous
                .is_some_and(|o| flat(o["location"].as_str().unwrap_or_default()) != flat(location))
            {
                return Err(CloudError::conflict("The location cannot be changed.")
                    .with_code("InvalidResourceLocation"));
            }
        }
        match kind {
            POLICY => self.validate_policy(ctx, id, next),
            FIREWALL => self.validate_firewall(ctx, id, next),
            _ => self.validate_group(ctx, id, next),
        }
    }

    fn validate_policy(
        &self,
        ctx: &RequestContext,
        id: &str,
        next: &Value,
    ) -> Result<(), CloudError> {
        let p = &next["properties"];
        one_of(
            &p["sku"]["tier"],
            &["Standard", "Premium", "Basic"],
            "sku.tier",
        )?;
        one_of(
            &p["threatIntelMode"],
            &["Alert", "Deny", "Off"],
            "threatIntelMode",
        )?;
        if !same(&p["sku"]["tier"], "Premium")
            && (!p["intrusionDetection"].is_null() || !p["transportSecurity"].is_null())
        {
            return Err(invalid(
                "InvalidRequestFormat",
                "Intrusion detection and TLS inspection need a Premium policy.",
            ));
        }
        // A chain of base policies must not come back to this one.
        let mut base = p["basePolicy"]["id"].as_str().map(str::to_string);
        for _ in 0..32 {
            let Some(current) = base else {
                return Ok(());
            };
            if current.eq_ignore_ascii_case(id) {
                break;
            }
            let rec = self
                .record(ctx, POLICY, &current)
                .ok_or_else(|| missing(&current))?;
            base = rec.body["properties"]["basePolicy"]["id"]
                .as_str()
                .map(str::to_string);
        }
        Err(invalid(
            "InvalidRequestFormat",
            "A firewall policy cannot be its own base policy.",
        ))
    }

    fn validate_firewall(
        &self,
        ctx: &RequestContext,
        id: &str,
        next: &Value,
    ) -> Result<(), CloudError> {
        let p = &next["properties"];
        one_of(&p["sku"]["name"], &["AZFW_VNet", "AZFW_Hub"], "sku.name")?;
        one_of(
            &p["sku"]["tier"],
            &["Standard", "Premium", "Basic"],
            "sku.tier",
        )?;
        one_of(
            &p["threatIntelMode"],
            &["Alert", "Deny", "Off"],
            "threatIntelMode",
        )?;
        let classic = [
            "networkRuleCollections",
            "applicationRuleCollections",
            "natRuleCollections",
        ];
        if let Some(policy) = p["firewallPolicy"]["id"].as_str() {
            let rec = self
                .record(ctx, POLICY, policy)
                .ok_or_else(|| missing(policy))?;
            if same(&rec.body["properties"]["sku"]["tier"], "Premium")
                && !same(&p["sku"]["tier"], "Premium")
            {
                return Err(invalid(
                    "InvalidRequestFormat",
                    "A Premium policy needs a Premium firewall.",
                ));
            }
            if classic.iter().any(|c| !items(&p[*c]).is_empty()) {
                return Err(invalid(
                    "InvalidRequestFormat",
                    "A firewall takes a firewall policy or classic rules, not both.",
                ));
            }
        }
        for list in classic {
            names(items(&p[list]), list)?;
            let priorities = items(&p[list])
                .iter()
                .map(|c| priority(&c["properties"]["priority"]))
                .collect::<Result<Vec<_>, _>>()?;
            unique_priorities(&priorities)?;
        }
        if same(&p["sku"]["name"], "AZFW_Hub") {
            return if p["virtualHub"]["id"].is_string() {
                Ok(())
            } else {
                Err(invalid("InvalidRequestFormat", "'virtualHub' is required."))
            };
        }
        let configs = items(&p["ipConfigurations"]);
        if configs.is_empty() {
            return Err(invalid(
                "AzureFirewallMissingIpConfiguration",
                "'ipConfigurations' is required.",
            ));
        }
        names(configs, "IP configuration")?;
        for (i, c) in configs.iter().enumerate() {
            if let Some(subnet) = c["properties"]["subnet"]["id"].as_str() {
                let named = subnet
                    .rsplit('/')
                    .next()
                    .is_some_and(|n| n.eq_ignore_ascii_case("AzureFirewallSubnet"));
                if !named {
                    return Err(invalid(
                        "AzureFirewallSubnetNameInvalid",
                        "The firewall's subnet must be named AzureFirewallSubnet.",
                    ));
                }
                if self.network_resource(ctx, subnet).is_none() {
                    return Err(missing(subnet));
                }
            } else if i == 0 {
                return Err(invalid(
                    "InvalidRequestFormat",
                    "The first IP configuration needs a subnet.",
                ));
            }
            if let Some(address) = c["properties"]["publicIPAddress"]["id"].as_str() {
                if self.network_resource(ctx, address).is_none() {
                    return Err(missing(address));
                }
                let taken = self.all(ctx, FIREWALL).iter().any(|r| {
                    !r.id.eq_ignore_ascii_case(id)
                        && items(&r.body["properties"]["ipConfigurations"])
                            .iter()
                            .any(|c| same(&c["properties"]["publicIPAddress"]["id"], address))
                });
                if taken {
                    return Err(invalid(
                        "PublicIPAddressInUse",
                        format!("Public IP address {address} is in use by another firewall."),
                    ));
                }
            }
        }
        Ok(())
    }

    fn validate_group(
        &self,
        ctx: &RequestContext,
        id: &str,
        next: &Value,
    ) -> Result<(), CloudError> {
        let p = &next["properties"];
        let own = priority(&p["priority"])?;
        let collections = items(&p["ruleCollections"]);
        names(collections, "rule collection")?;
        let priorities = collections
            .iter()
            .map(|c| priority(&c["priority"]))
            .collect::<Result<Vec<_>, _>>()?;
        unique_priorities(&priorities)?;
        for c in collections {
            collection(c)?;
        }
        let (policy, _) = id
            .rsplit_once("/ruleCollectionGroups/")
            .or_else(|| id.rsplit_once("/rulecollectiongroups/"))
            .unwrap_or_default();
        let clash = self
            .generic
            .engine()
            .list(
                &ctx.sandbox,
                GROUP,
                &format!("{}/", policy.to_ascii_lowercase()),
            )
            .into_iter()
            .any(|r| !r.id.eq_ignore_ascii_case(id) && r.body["properties"]["priority"] == own);
        if clash {
            return Err(invalid(
                "FirewallPolicyRuleCollectionGroupPriorityInUse",
                format!("Another rule collection group of this policy has priority {own}."),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn subnet_addresses_and_rules() {
        assert_eq!(
            first_usable(&json!("10.0.1.0/26")).as_deref(),
            Some("10.0.1.4")
        );
        assert_eq!(first_usable(&json!(null)), None);
        assert!(rule(&json!({"ruleType": "NetworkRule", "name": "a"})).is_err());
    }
}
