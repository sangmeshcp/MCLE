//! The resource types a template deployment creates, each through its own service's `PUT`.
//! Anything else is refused: the generic resource handler would store any body and look done.

pub struct Type {
    pub name: &'static str,
    /// The template members that become the request body.
    pub members: &'static [&'static str],
}

impl Type {
    pub fn accepts(&self, member: &str) -> bool {
        self.members.contains(&member)
    }
}

const fn t(name: &'static str, members: &'static [&'static str]) -> Type {
    Type { name, members }
}

pub const DEPLOYMENT: &str = "Microsoft.Resources/deployments";

pub const TYPES: &[Type] = &[
    t(
        "Microsoft.Storage/storageAccounts",
        &["location", "tags", "properties", "sku", "kind", "identity"],
    ),
    t(
        "Microsoft.Storage/storageAccounts/blobServices/containers",
        &["properties"],
    ),
    t(
        "Microsoft.ServiceBus/namespaces",
        &["location", "tags", "properties", "sku", "identity"],
    ),
    t("Microsoft.ServiceBus/namespaces/queues", &["properties"]),
    t("Microsoft.ServiceBus/namespaces/topics", &["properties"]),
    t(
        "Microsoft.ServiceBus/namespaces/topics/subscriptions",
        &["properties"],
    ),
    t(
        "Microsoft.EventHub/namespaces",
        &["location", "tags", "properties", "sku", "identity"],
    ),
    t("Microsoft.EventHub/namespaces/eventhubs", &["properties"]),
    t(
        "Microsoft.KeyVault/vaults",
        &["location", "tags", "properties"],
    ),
    t(
        "Microsoft.ManagedIdentity/userAssignedIdentities",
        &["location", "tags"],
    ),
    t(DEPLOYMENT, &["properties"]),
];

pub fn lookup(name: &str) -> Option<&'static Type> {
    TYPES.iter().find(|t| t.name.eq_ignore_ascii_case(name))
}

/// The types of one namespace, without it.
pub fn of(namespace: &str) -> impl Iterator<Item = (&'static str, &'static Type)> + '_ {
    TYPES.iter().filter_map(move |t| {
        let (ns, rest) = t.name.split_once('/')?;
        ns.eq_ignore_ascii_case(namespace).then_some((rest, t))
    })
}

/// The template functions that are evaluated; any other fails validation.
pub const FUNCTIONS: &[&str] = &[
    "add",
    "and",
    "base64",
    "bool",
    "coalesce",
    "concat",
    "contains",
    "copyindex",
    "createarray",
    "createobject",
    "deployment",
    "div",
    "empty",
    "equals",
    "false",
    "first",
    "format",
    "greater",
    "greaterorequals",
    "guid",
    "if",
    "int",
    "join",
    "json",
    "last",
    "length",
    "less",
    "lessorequals",
    "mod",
    "mul",
    "not",
    "null",
    "or",
    "parameters",
    "reference",
    "replace",
    "resourcegroup",
    "resourceid",
    "split",
    "string",
    "sub",
    "subscription",
    "substring",
    "tolower",
    "toupper",
    "trim",
    "true",
    "union",
    "uniquestring",
    "variables",
];
