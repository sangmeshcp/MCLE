//! The global catalog entries MCLE provisions through the resource controller: services,
//! their plans and the locations each plan deploys to. Ids are readable: a plan is
//! `<service>-<plan>`, a deployment `<service>-<plan>-<location>`.

use serde_json::{json, Value};

pub const REGIONS: [&str; 10] = [
    "us-south", "us-east", "eu-gb", "eu-de", "eu-es", "jp-tok", "jp-osa", "au-syd", "ca-tor",
    "br-sao",
];

/// `(name, display name, plans, global)`: a global service deploys to `global` only.
pub const SERVICES: [(&str, &str, &[&str], bool); 17] = [
    (
        "cloud-object-storage",
        "Cloud Object Storage",
        &["lite", "standard", "cos-one-rate-plan"],
        true,
    ),
    ("kms", "Key Protect", &["tiered-pricing"], false),
    (
        "secrets-manager",
        "Secrets Manager",
        &["trial", "standard"],
        false,
    ),
    (
        "messagehub",
        "Event Streams",
        &["lite", "standard", "enterprise-3nodes-2tb"],
        false,
    ),
    (
        "databases-for-postgresql",
        "Databases for PostgreSQL",
        &["standard"],
        false,
    ),
    (
        "databases-for-mysql",
        "Databases for MySQL",
        &["standard"],
        false,
    ),
    (
        "databases-for-redis",
        "Databases for Redis",
        &["standard"],
        false,
    ),
    (
        "databases-for-mongodb",
        "Databases for MongoDB",
        &["standard"],
        false,
    ),
    (
        "databases-for-elasticsearch",
        "Databases for Elasticsearch",
        &["standard"],
        false,
    ),
    (
        "messages-for-rabbitmq",
        "Messages for RabbitMQ",
        &["standard"],
        false,
    ),
    (
        "dashdb-for-transactions",
        "Db2",
        &["free", "standard", "enterprise", "performance"],
        false,
    ),
    ("dns-svcs", "DNS Services", &["standard-dns"], true),
    (
        "internet-svcs",
        "Internet Services",
        &["standard-next", "trial"],
        true,
    ),
    (
        "event-notifications",
        "Event Notifications",
        &["lite", "standard"],
        false,
    ),
    ("logs", "Cloud Logs", &["standard"], false),
    ("cloudantnosqldb", "Cloudant", &["lite", "standard"], false),
    (
        "sysdig-monitor",
        "Cloud Monitoring",
        &["lite", "graduated-tier"],
        false,
    ),
];

fn locations(global: bool) -> Vec<&'static str> {
    if global {
        vec!["global"]
    } else {
        REGIONS.to_vec()
    }
}

fn catalog_crn(id: &str) -> String {
    format!("crn:v1:bluemix:public:globalcatalog::::deployment:{id}")
}

fn service_entry(name: &str, display: &str) -> Value {
    json!({
        "id": name,
        "name": name,
        "kind": "service",
        "active": true,
        "disabled": false,
        "catalog_crn": format!("crn:v1:bluemix:public:globalcatalog::::service:{name}"),
        "url": format!("https://globalcatalog.cloud.ibm.com/api/v1/{name}"),
        "overview_ui": {"en": {"display_name": display, "description": display}},
        "children": [],
        "metadata": {"service": {"rc_provisionable": true, "iam_compatible": true, "bindable": true,
            "plan_updateable": true, "service_key_supported": true, "unique_api_key": false, "state": "active"}},
    })
}

fn plan_entry(service: &str, plan: &str) -> Value {
    let id = format!("{service}-{plan}");
    json!({
        "id": id,
        "name": plan,
        "kind": "plan",
        "active": true,
        "parent_id": service,
        "catalog_crn": format!("crn:v1:bluemix:public:globalcatalog::::plan:{id}"),
        "url": format!("https://globalcatalog.cloud.ibm.com/api/v1/{id}"),
        "overview_ui": {"en": {"display_name": plan}},
        "children": [],
    })
}

fn deployment_entry(service: &str, plan: &str, location: &str) -> Value {
    let id = format!("{service}-{plan}-{location}");
    let target = if location == "global" {
        "crn:v1:bluemix:public::global::::".to_string()
    } else {
        format!("crn:v1:bluemix:public::{location}::::")
    };
    json!({
        "id": id,
        "name": id,
        "kind": "deployment",
        "active": true,
        "parent_id": format!("{service}-{plan}"),
        "catalog_crn": catalog_crn(&id),
        "url": format!("https://globalcatalog.cloud.ibm.com/api/v1/{id}"),
        "metadata": {"rc_compatible": true, "iam_compatible": true,
            "deployment": {"deployment_id": id, "location": location, "target_crn": target}},
    })
}

pub fn services() -> Vec<Value> {
    SERVICES
        .iter()
        .map(|(n, d, _, _)| service_entry(n, d))
        .collect()
}

/// Plans of `service`.
pub fn plans(service: &str) -> Vec<Value> {
    SERVICES
        .iter()
        .filter(|s| s.0 == service)
        .flat_map(|(n, _, plans, _)| plans.iter().map(move |p| plan_entry(n, p)))
        .collect()
}

/// Deployments of plan `plan_id`.
pub fn deployments(plan_id: &str) -> Vec<Value> {
    match plan(plan_id) {
        Some((service, plan, global)) => locations(global)
            .into_iter()
            .map(|l| deployment_entry(service, plan, l))
            .collect(),
        None => Vec::new(),
    }
}

/// `(service, plan, global)` of a plan id.
pub fn plan(plan_id: &str) -> Option<(&'static str, &'static str, bool)> {
    SERVICES.iter().find_map(|(n, _, plans, g)| {
        let p = plan_id.strip_prefix(n)?.strip_prefix('-')?;
        plans.iter().find(|x| **x == p).map(|x| (*n, *x, *g))
    })
}

/// `(service, location)` of a deployment's catalog CRN or id.
pub fn deployment(target: &str) -> Option<(&'static str, String)> {
    let id = target.rsplit(':').next().unwrap_or(target);
    SERVICES.iter().find_map(|(n, _, plans, g)| {
        let rest = id.strip_prefix(n)?.strip_prefix('-')?;
        plans.iter().find_map(|p| {
            let loc = rest.strip_prefix(p)?.strip_prefix('-')?;
            locations(*g).contains(&loc).then(|| (*n, loc.to_string()))
        })
    })
}

/// The `extensions` a new instance of `service` reports: where its API is served.
pub fn extensions(service: &str, location: &str, guid: &str) -> Value {
    match service {
        "kms" => json!({"endpoints": {
            "public": format!("https://{location}.kms.cloud.ibm.com"),
            "private": format!("https://private.{location}.kms.cloud.ibm.com"),
        }}),
        "secrets-manager" => {
            json!({"virtual_private_endpoints": {"dns_hosts": [guid], "dns_domain": "appdomain.cloud"},
            "endpoints": {
                "public": format!("https://{guid}.{location}.secrets-manager.appdomain.cloud"),
                "private": format!("https://{guid}.private.{location}.secrets-manager.appdomain.cloud"),
            }})
        }
        // The Terraform provider adds the scheme itself.
        "cloudantnosqldb" => json!({"endpoints": {
            "public": format!("{guid}-bluemix.cloudantnosqldb.appdomain.cloud"),
        }}),
        _ => json!({}),
    }
}

/// Any catalog entry by id: a service, plan or deployment.
pub fn entry(id: &str) -> Option<Value> {
    if let Some((n, d, _, _)) = SERVICES.iter().find(|s| s.0 == id) {
        return Some(service_entry(n, d));
    }
    if let Some((s, p, _)) = plan(id) {
        return Some(plan_entry(s, p));
    }
    let (service, loc) = deployment(id)?;
    let plan = id
        .strip_prefix(service)?
        .strip_prefix('-')?
        .strip_suffix(loc.as_str())?
        .strip_suffix('-')?;
    Some(deployment_entry(service, plan, &loc))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip() {
        assert_eq!(
            plan("kms-tiered-pricing"),
            Some(("kms", "tiered-pricing", false))
        );
        assert_eq!(
            deployment(&catalog_crn("cloud-object-storage-standard-global")),
            Some(("cloud-object-storage", "global".into()))
        );
        assert_eq!(deployments("secrets-manager-trial").len(), REGIONS.len());
        assert_eq!(
            entry("messagehub-lite-eu-de").unwrap()["kind"],
            "deployment"
        );
        assert!(entry("nope").is_none());
    }
}
