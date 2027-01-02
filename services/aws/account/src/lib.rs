#![forbid(unsafe_code)]

//! Account Management: the account's contacts and the regions it has.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::sync::Arc;

const CONTACT_TYPES: [&str; 3] = ["BILLING", "OPERATIONS", "SECURITY"];

/// Regions every account has.
const DEFAULT_REGIONS: [&str; 17] = [
    "ap-northeast-1",
    "ap-northeast-2",
    "ap-northeast-3",
    "ap-south-1",
    "ap-southeast-1",
    "ap-southeast-2",
    "ca-central-1",
    "eu-central-1",
    "eu-north-1",
    "eu-west-1",
    "eu-west-2",
    "eu-west-3",
    "sa-east-1",
    "us-east-1",
    "us-east-2",
    "us-west-1",
    "us-west-2",
];

/// Regions an account must opt in to.
const OPT_IN_REGIONS: [&str; 17] = [
    "af-south-1",
    "ap-east-1",
    "ap-east-2",
    "ap-south-2",
    "ap-southeast-3",
    "ap-southeast-4",
    "ap-southeast-5",
    "ap-southeast-6",
    "ap-southeast-7",
    "ca-west-1",
    "eu-central-2",
    "eu-south-1",
    "eu-south-2",
    "il-central-1",
    "me-central-1",
    "me-south-1",
    "mx-central-1",
];

pub struct Account {
    contacts: Store<Value>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Account {
        contacts: Store::new(host.state.clone(), "account-contacts"),
    })
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ValidationException")
}

fn missing(message: impl Into<String>) -> CloudError {
    CloudError::not_found(message).with_code("ResourceNotFoundException")
}

/// Checks each `(member, longest, required)` of a contact.
fn check(contact: &Value, members: &[(&str, usize, bool)]) -> Result<Value, CloudError> {
    let mut out = json!({});
    for (member, longest, required) in members {
        match contact[*member].as_str() {
            Some(v) if !v.is_empty() && v.chars().count() <= *longest => out[*member] = json!(v),
            None if !required => {}
            _ => return Err(invalid(format!("Invalid {member}"))),
        }
    }
    Ok(out)
}

fn regions() -> Vec<(&'static str, &'static str)> {
    let mut all: Vec<_> = DEFAULT_REGIONS
        .iter()
        .map(|r| (*r, "ENABLED_BY_DEFAULT"))
        .chain(OPT_IN_REGIONS.iter().map(|r| (*r, "DISABLED")))
        .collect();
    all.sort_unstable();
    all
}

impl Account {
    fn run(&self, ctx: &RequestContext, op: &str, body: &Value) -> Result<Value, CloudError> {
        let account = match &ctx.scope {
            Scope::Aws { account, .. } => account.clone(),
            _ => "000000000000".into(),
        };
        if let Some(other) = body["AccountId"].as_str() {
            if other != account {
                return Err(CloudError::access_denied(
                    "only an organization's management account names another account, and MCLE \
                     does not serve that",
                )
                .with_code("AccessDeniedException"));
            }
        }
        let sandbox = &ctx.sandbox;
        let alternate = || {
            body["AlternateContactType"]
                .as_str()
                .filter(|t| CONTACT_TYPES.contains(t))
                .map(|t| format!("{account}/{t}"))
                .ok_or_else(|| invalid("AlternateContactType is BILLING, OPERATIONS or SECURITY"))
        };
        let primary = format!("{account}/primary");
        Ok(match op {
            "PutAlternateContact" => {
                let key = alternate()?;
                let mut contact = check(
                    body,
                    &[
                        ("Name", 64, true),
                        ("Title", 50, true),
                        ("EmailAddress", 254, true),
                        ("PhoneNumber", 25, true),
                    ],
                )?;
                if !contact["EmailAddress"]
                    .as_str()
                    .is_some_and(|e| e.contains('@'))
                {
                    return Err(invalid("Invalid EmailAddress"));
                }
                contact["AlternateContactType"] = body["AlternateContactType"].clone();
                self.contacts.put(sandbox, &key, &contact)?;
                json!({})
            }
            "GetAlternateContact" => {
                let contact = self
                    .contacts
                    .get(sandbox, &alternate()?)
                    .ok_or_else(|| missing("No contact of that type"))?;
                json!({ "AlternateContact": contact })
            }
            "DeleteAlternateContact" => {
                if self.contacts.delete(sandbox, &alternate()?).is_none() {
                    return Err(missing("No contact of that type"));
                }
                json!({})
            }
            "PutContactInformation" => {
                let info = &body["ContactInformation"];
                let contact = check(
                    info,
                    &[
                        ("FullName", 50, true),
                        ("AddressLine1", 60, true),
                        ("AddressLine2", 60, false),
                        ("AddressLine3", 60, false),
                        ("City", 50, true),
                        ("StateOrRegion", 50, false),
                        ("DistrictOrCounty", 50, false),
                        ("PostalCode", 20, true),
                        ("CountryCode", 2, true),
                        ("PhoneNumber", 20, true),
                        ("CompanyName", 50, false),
                        ("WebsiteUrl", 256, false),
                    ],
                )?;
                self.contacts.put(sandbox, &primary, &contact)?;
                json!({})
            }
            "GetContactInformation" => {
                let contact = self
                    .contacts
                    .get(sandbox, &primary)
                    .ok_or_else(|| missing("No contact information has been set"))?;
                json!({ "ContactInformation": contact })
            }
            "ListRegions" => {
                let wanted = body["RegionOptStatusContains"].as_array();
                let all: Vec<Value> = regions()
                    .into_iter()
                    .filter(|(_, status)| wanted.is_none_or(|w| w.iter().any(|s| s == status)))
                    .map(|(name, status)| json!({ "RegionName": name, "RegionOptStatus": status }))
                    .collect();
                let from = match body["NextToken"].as_str() {
                    None => 0,
                    Some(t) => t
                        .parse::<usize>()
                        .ok()
                        .filter(|n| *n <= all.len())
                        .ok_or_else(|| invalid("Invalid NextToken"))?,
                };
                let size = body["MaxResults"]
                    .as_u64()
                    .map_or(50, |n| (n as usize).clamp(1, 50));
                let total = all.len();
                let mut out = json!({
                    "Regions": all.into_iter().skip(from).take(size).collect::<Vec<_>>(),
                });
                if from + size < total {
                    out["NextToken"] = json!((from + size).to_string());
                }
                out
            }
            "GetRegionOptStatus" => {
                let wanted = body["RegionName"].as_str().unwrap_or_default();
                let (name, status) = regions()
                    .into_iter()
                    .find(|(name, _)| *name == wanted)
                    .ok_or_else(|| invalid(format!("Unknown region: {wanted}")))?;
                json!({ "RegionName": name, "RegionOptStatus": status })
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Account {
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
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        self.run(ctx, meta.name, &input.body).map(OpOutput::json)
    }
}
