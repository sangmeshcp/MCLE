//! Names Azure keeps unique worldwide: each is a DNS label under one of its domains. A sandbox
//! is a world of its own.

use crate::shaper::arm_type;
use mcle_engine_crud::CrudEngine;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, SandboxId};
use serde_json::Value;

struct Namespace {
    types: &'static [&'static str],
    /// The property holding the name, where it is not the resource's own.
    property: Option<&'static str>,
    /// The soft-deleted type that keeps the name, and the property naming what was deleted.
    deleted: Option<(&'static str, &'static str)>,
    /// The name is a label under a regional domain, so each region has its own.
    regional: bool,
    code: &'static str,
    message: &'static str,
}

const fn plain(
    types: &'static [&'static str],
    code: &'static str,
    message: &'static str,
) -> Namespace {
    Namespace {
        types,
        property: None,
        deleted: None,
        regional: false,
        code,
        message,
    }
}

const NAMESPACES: &[Namespace] = &[
    Namespace {
        regional: true,
        ..plain(
            &["Microsoft.EventGrid/topics", "Microsoft.EventGrid/domains"],
            "Conflict",
            "The name '{}' is already in use in this region.",
        )
    },
    plain(
        &["Microsoft.Storage/storageAccounts"],
        "StorageAccountAlreadyTaken",
        "The storage account named {} is already taken.",
    ),
    Namespace {
        deleted: Some(("Microsoft.KeyVault/locations/deletedVaults", "vaultId")),
        ..plain(
            &["Microsoft.KeyVault/vaults"],
            "VaultAlreadyExists",
            "The vault name '{}' is already in use. Vault names are globally unique.",
        )
    },
    plain(
        &["Microsoft.DocumentDB/databaseAccounts"],
        "BadRequest",
        "Dns record for {} under zone Document is already taken.",
    ),
    plain(
        &["Microsoft.AppConfiguration/configurationStores"],
        "NameUnavailable",
        "The specified name '{}' is already in use.",
    ),
    // Both live under servicebus.windows.net.
    plain(
        &[
            "Microsoft.ServiceBus/namespaces",
            "Microsoft.EventHub/namespaces",
        ],
        "Conflict",
        "The namespace name '{}' is not available.",
    ),
    plain(
        &["Microsoft.Sql/servers"],
        "NameAlreadyExists",
        "The name '{}' already exists. Choose a different name.",
    ),
    plain(
        &["Microsoft.DBforPostgreSQL/flexibleServers"],
        "ServerNameAlreadyExists",
        "The server name '{}' already exists.",
    ),
    plain(
        &["Microsoft.DBforMySQL/flexibleServers"],
        "ServerNameAlreadyExists",
        "The server name '{}' already exists.",
    ),
    plain(
        &["Microsoft.Cache/redis"],
        "NameNotAvailable",
        "The name '{}' is not available.",
    ),
    plain(
        &["Microsoft.Web/sites"],
        "Conflict",
        "Website with given name {} already exists.",
    ),
    Namespace {
        deleted: Some((
            "Microsoft.ApiManagement/locations/deletedservices",
            "serviceId",
        )),
        ..plain(
            &["Microsoft.ApiManagement/service"],
            "ServiceAlreadyExists",
            "Api service already exists: {}",
        )
    },
    Namespace {
        property: Some("customSubDomainName"),
        ..plain(
            &["Microsoft.CognitiveServices/accounts"],
            "CustomDomainInUse",
            "The subdomain name '{}' is not available as it's already used by a resource.",
        )
    },
];

fn namespace(kind: &str) -> Option<&'static Namespace> {
    NAMESPACES
        .iter()
        .find(|n| n.types.iter().any(|t| t.eq_ignore_ascii_case(kind)))
}

fn segments(id: &str) -> Vec<String> {
    id.split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

/// The name the resource at `id` with `body` claims in its namespace.
fn claimed<'a>(ns: &Namespace, id: &'a str, body: &'a Value) -> Option<&'a str> {
    match ns.property {
        Some(p) => body["properties"][p].as_str().filter(|v| !v.is_empty()),
        None => id.rsplit('/').find(|s| !s.is_empty()),
    }
}

/// The id a soft-deleted record stands for.
fn deleted_from(property: &str, id: &str, body: &Value) -> Vec<String> {
    segments(body["properties"][property].as_str().unwrap_or(id))
}

/// `East US` and `eastus` are one region.
fn region(body: &Value) -> String {
    body["location"]
        .as_str()
        .unwrap_or_default()
        .replace(' ', "")
        .to_ascii_lowercase()
}

/// Whether a resource other than `own` holds `name` in `ns`, and in `location` when the
/// namespace is regional.
fn held(
    engine: &CrudEngine,
    sb: &SandboxId,
    ns: &Namespace,
    name: &str,
    own: &str,
    location: &str,
) -> bool {
    let own = segments(own);
    engine
        .list_all_with_id_prefix(sb, "/subscriptions/")
        .iter()
        // Records a service keeps beside a resource share its path but are not one.
        .filter(|r| {
            r.body["id"]
                .as_str()
                .is_some_and(|id| segments(id) == segments(&r.id))
        })
        .any(|r| {
            let kind = arm_type(&r.id);
            let holder = if ns.types.iter().any(|t| t.eq_ignore_ascii_case(&kind)) {
                segments(&r.id)
            } else {
                match ns.deleted {
                    Some((t, p)) if t.eq_ignore_ascii_case(&kind) => {
                        deleted_from(p, &r.id, &r.body)
                    }
                    _ => return false,
                }
            };
            holder != own
                && (!ns.regional || region(&r.body) == location)
                && claimed(ns, &r.id, &r.body).is_some_and(|n| n.eq_ignore_ascii_case(name))
        })
}

/// Whether `name` is a DNS label of `min` to `max` characters: letters, digits and inner
/// hyphens. `letter_first` also refuses a leading digit.
pub fn valid_label(name: &str, min: usize, max: usize, letter_first: bool) -> bool {
    (min..=max).contains(&name.len())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !(letter_first && name.starts_with(|c: char| c.is_ascii_digit()))
}

/// What checkNameAvailability answers for a resource of type `kind`.
pub fn available(engine: &CrudEngine, sb: &SandboxId, kind: &str, name: &str) -> bool {
    namespace(kind).is_none_or(|ns| !held(engine, sb, ns, name, "", ""))
}

/// Refuses a write by which the resource at `id` would take a name another holds.
/// `previous` is its body before the write: a name it already had stays its own.
pub fn claim(
    engine: &CrudEngine,
    sb: &SandboxId,
    id: &str,
    body: &Value,
    previous: Option<&Value>,
) -> Result<(), CloudError> {
    let Some(ns) = namespace(&arm_type(id)) else {
        return Ok(());
    };
    let Some(name) = claimed(ns, id, body) else {
        return Ok(());
    };
    let kept = previous
        .and_then(|p| claimed(ns, id, p))
        .is_some_and(|p| p.eq_ignore_ascii_case(name));
    if kept || !held(engine, sb, ns, name, id, &region(body)) {
        return Ok(());
    }
    let message = ns.message.replace("{}", name);
    Err(match ns.code {
        "BadRequest" | "CustomDomainInUse" => CloudError::invalid(message),
        _ => CloudError::new(ErrorKind::Conflict, message),
    }
    .with_code(ns.code))
}
