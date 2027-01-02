//! Amazon DocumentDB and Amazon Neptune. Their APIs are the RDS API: the same endpoint,
//! signing name and version, and no request says which product sent it. A cluster's engine,
//! `docdb` or `neptune`, is what sets them apart.

use crate::*;
use mcle_engine_dbserver::Endpoint;
use std::collections::BTreeMap;

pub(crate) const CLASSES: &[&str] = &["db.t3.medium", "db.r5.large", "db.r5.xlarge"];

/// ArcadeDB's HTTP and Bolt ports, published beside Gremlin.
const ARCADEDB_HTTP: u16 = 2480;
const ARCADEDB_BOLT: u16 = 7687;

fn is_family(engine: &str) -> bool {
    matches!(engine, "docdb" | "neptune")
}

/// What a new cluster of these engines must and must not say.
pub(crate) fn check_cluster(engine: &str, b: &Value) -> Result<(), CloudError> {
    if !is_family(engine) {
        return Ok(());
    }
    let user = opt_str(b, "MasterUsername");
    let password = opt_str(b, "MasterUserPassword");
    if engine == "neptune" {
        if user.is_some() || password.is_some() {
            return Err(combination(
                "Neptune has no master user: leave MasterUsername and MasterUserPassword out.",
            ));
        }
        return Ok(());
    }
    let Some(user) = user else {
        return Err(invalid("The parameter MasterUsername must be provided."));
    };
    let named = user.len() <= 63
        && user.starts_with(|c: char| c.is_ascii_alphabetic())
        && user.chars().all(|c| c.is_ascii_alphanumeric());
    if !named {
        return Err(invalid(
            "MasterUsername must be up to 63 letters and digits, starting with a letter.",
        ));
    }
    let managed = bool_of(b, "ManageMasterUserPassword") == Some(true);
    let valid = password.is_some_and(|p| {
        (8..=100).contains(&p.len())
            && p.chars()
                .all(|c| c.is_ascii_graphic() && !"/\"@".contains(c))
    });
    if !valid && !(managed && password.is_none()) {
        return Err(invalid(
            "MasterUserPassword must be 8 to 100 printable characters other than /, \" and @.",
        ));
    }
    Ok(())
}

/// What a running server cannot honour.
pub(crate) fn check_server(engine: &str, b: &Value) -> Result<(), CloudError> {
    if engine == "neptune" && bool_of(b, "EnableIAMDatabaseAuthentication") == Some(true) {
        return Err(combination(
            "MCLE's Neptune stand-in does not check IAM database authentication, so it cannot \
             start a database with it enabled.",
        ));
    }
    if engine == "docdb" && opt_str(b, "MasterUserPassword").is_none() {
        return Err(combination(
            "MCLE needs MasterUserPassword to start a DocumentDB server.",
        ));
    }
    Ok(())
}

/// DocumentDB and Neptune instances live in a cluster of their own engine.
pub(crate) fn check_member(
    engine: Option<&str>,
    cluster: Option<&Value>,
) -> Result<(), CloudError> {
    let own = cluster.and_then(|c| c["Engine"].as_str());
    let Some(engine) = engine.or(own) else {
        return Ok(());
    };
    match own {
        None if is_family(engine) => Err(invalid(format!(
            "A {engine} instance needs DBClusterIdentifier."
        ))),
        Some(own) if own != engine && (is_family(engine) || is_family(own)) => Err(combination(
            format!("The cluster's engine is {own}, not {engine}."),
        )),
        _ => Ok(()),
    }
}

pub(crate) fn server_spec(spec: Spec) -> Spec {
    match spec.engine {
        Engine::Arcadedb => spec.with_ports(&[ARCADEDB_HTTP, ARCADEDB_BOLT]),
        Engine::Documentdb => spec.stable_ports(),
        _ => spec,
    }
}

/// The API has room for one port, so the others are only in the log.
pub(crate) fn announce(cluster: &str, server: &Endpoint, ports: &BTreeMap<u16, u16>) {
    if let (Some(http), Some(bolt)) = (ports.get(&ARCADEDB_HTTP), ports.get(&ARCADEDB_BOLT)) {
        tracing::info!(
            "Neptune cluster {cluster}: Gremlin ws://{host}:{gremlin}/gremlin, ArcadeDB HTTP \
             http://{host}:{http}/api/v1/command/graph, Bolt bolt://{host}:{bolt}; user root",
            host = server.host,
            gremlin = server.port,
        );
    }
}

pub(crate) fn shape_cluster(engine: &str, b: &Value, body: &mut Value) {
    if !is_family(engine) {
        return;
    }
    if let Some(o) = body.as_object_mut() {
        if b.get("StorageType").is_none_or(Value::is_null) {
            o.remove("StorageType");
        }
        o.remove("EngineLifecycleSupport");
        o.remove("HttpEndpointEnabled");
        if engine == "neptune" {
            o.insert("MasterUsername".into(), json!("admin"));
        }
    }
}

pub(crate) fn shape_instance(engine: &str, body: &mut Value) {
    if !is_family(engine) {
        return;
    }
    if let Some(o) = body.as_object_mut() {
        o.remove("OptionGroupMemberships");
        o.remove("EngineLifecycleSupport");
    }
}
