//! Servers behind IBM Cloud Databases instances, shared by the resource controller (which
//! provisions them) and the Cloud Databases API.

use mcle_engine_dbserver::{DbServers, Endpoint, Engine, Spec};
use mcle_sdk::{CloudError, Host, RequestContext};
use serde_json::{json, Value};

/// The database every deployment is created with.
pub const DATABASE: &str = "ibmclouddb";
pub const ADMIN: &str = "admin";

/// The server engine of a `databases-for-*` service.
pub fn engine(service: &str) -> Option<Engine> {
    match service {
        "databases-for-postgresql" => Some(Engine::Postgres),
        "databases-for-mysql" => Some(Engine::Mysql),
        "databases-for-redis" => Some(Engine::Redis),
        "databases-for-elasticsearch" => Some(Engine::Opensearch),
        _ => None,
    }
}

pub fn version(instance: &Value) -> String {
    let given = instance["parameters"]["version"]
        .as_str()
        .map(str::to_string)
        .or_else(|| {
            instance["parameters"]["version"]
                .as_f64()
                .map(|v| v.to_string())
        });
    given.unwrap_or_else(|| {
        match instance["resource_id"].as_str().unwrap_or_default() {
            "databases-for-postgresql" => "16",
            "databases-for-mysql" => "8.0",
            "databases-for-redis" => "7.2",
            "databases-for-mongodb" => "7.0",
            "databases-for-elasticsearch" => "8.15",
            "messages-for-rabbitmq" => "3.13",
            _ => "1",
        }
        .to_string()
    })
}

pub fn key(ctx: &RequestContext, guid: &str) -> String {
    format!("{}/ibm-databases/{guid}", ctx.sandbox.0)
}

/// `parameters.admin_password`, else a password derived from the instance guid.
pub fn admin_password(instance: &Value) -> String {
    if let Some(p) = instance["parameters"]["admin_password"]
        .as_str()
        .filter(|p| !p.is_empty())
    {
        return p.to_string();
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in instance["guid"].as_str().unwrap_or_default().bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("Mcle{h:016x}")
}

/// The instance's server: started on first use when sidecars are on, or the external one.
pub async fn ensure(
    host: &Host,
    ctx: &RequestContext,
    instance: &Value,
) -> Result<Option<Endpoint>, CloudError> {
    let service = instance["resource_id"].as_str().unwrap_or_default();
    let Some(engine) = engine(service) else {
        return Ok(None);
    };
    let servers = DbServers::of(host);
    if !servers.active(engine) {
        return Ok(None);
    }
    let key = key(ctx, instance["guid"].as_str().unwrap_or_default());
    if engine == Engine::Opensearch && !servers.claim(engine, &key) {
        return Err(CloudError::internal(
            "MCLE: the external OpenSearch server serves one deployment, and another one has it",
        ));
    }
    let mut spec = Spec::new(engine)
        .version(version(instance))
        .password(admin_password(instance));
    match engine {
        Engine::Redis => {}
        Engine::Opensearch => spec = spec.user(ADMIN).elasticsearch(),
        _ => spec = spec.user(ADMIN).database(DATABASE),
    }
    servers
        .ensure(&key, &spec)
        .await
        .map_err(CloudError::internal)
}

pub async fn release(host: &Host, ctx: &RequestContext, instance: &Value) {
    if engine(instance["resource_id"].as_str().unwrap_or_default()).is_some() {
        DbServers::of(host)
            .release(&key(ctx, instance["guid"].as_str().unwrap_or_default()))
            .await;
    }
}

/// Creates (or resets) a login on the instance's server; the credentials to use are
/// returned, which for a user-supplied server are its own.
pub async fn login(
    host: &Host,
    ctx: &RequestContext,
    instance: &Value,
    ep: &Endpoint,
    user: &str,
    password: &str,
) -> Result<(String, String), CloudError> {
    if ep.external {
        return Ok((ep.user.clone(), ep.password.clone()));
    }
    match engine(instance["resource_id"].as_str().unwrap_or_default()) {
        Some(Engine::Redis) => return Ok((String::new(), ep.password.clone())),
        // Its security plugin is off, so it takes any login.
        Some(Engine::Opensearch) => return Ok((user.to_string(), password.to_string())),
        _ => {}
    }
    DbServers::of(host)
        .create_user(
            &key(ctx, instance["guid"].as_str().unwrap_or_default()),
            user,
            password,
        )
        .await
        .map_err(CloudError::internal)?;
    Ok((user.to_string(), password.to_string()))
}

/// Shown in composed strings when the password is not known, as Cloud Databases does.
const PLACEHOLDER: &str = "$PASSWORD";

/// The `connection` object of resource key credentials and the Cloud Databases API. Without a
/// password, composed strings carry a placeholder and `authentication.password` is empty.
/// `database` is the server's, when it is one of the user's own, which MCLE creates nothing on.
/// `live` says that a server answers at `host`, which for OpenSearch is over plain HTTP.
pub fn connection(
    instance: &Value,
    host: &str,
    port: u16,
    user: &str,
    secret: Option<&str>,
    live: bool,
    database: Option<&str>,
) -> Value {
    let database = database.filter(|d| !d.is_empty()).unwrap_or(DATABASE);
    let password = secret.unwrap_or(PLACEHOLDER);
    let service = instance["resource_id"].as_str().unwrap_or_default();
    let enc = |s: &str| {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'$' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect::<String>()
    };
    let (name, scheme, path, query) = match (engine(service), service) {
        (Some(Engine::Mysql), _) => ("mysql", "mysql", format!("/{database}"), ""),
        (Some(Engine::Redis), _) => ("rediss", "redis", "/0".to_string(), ""),
        (_, "databases-for-mongodb") => (
            "mongodb",
            "mongodb",
            format!("/{database}"),
            "?authSource=admin",
        ),
        (_, "databases-for-elasticsearch") if live => ("https", "http", "/".to_string(), ""),
        (_, "databases-for-elasticsearch") => ("https", "https", "/".to_string(), ""),
        (_, "databases-for-etcd") => ("grpc", "https", "/".to_string(), ""),
        (_, "messages-for-rabbitmq") => ("amqps", "amqps", String::new(), ""),
        _ => (
            "postgres",
            "postgres",
            format!("/{database}"),
            "?sslmode=disable",
        ),
    };
    let auth = if user.is_empty() {
        format!(":{}@", enc(password))
    } else {
        format!("{}:{}@", enc(user), enc(password))
    };
    let composed = format!("{scheme}://{auth}{host}:{port}{path}{query}");
    let mut conn = json!({
        "type": "uri",
        "composed": [composed],
        "scheme": scheme,
        "hosts": [{"hostname": host, "port": port}],
        "path": path,
        "query_options": match query.trim_start_matches('?').split_once('=') {
            Some((k, v)) => json!({ k: v }),
            None => json!({}),
        },
        "authentication": {"method": "direct", "username": user, "password": secret.unwrap_or_default()},
        "certificate": {"name": "", "certificate_base64": ""},
    });
    if matches!(name, "postgres" | "mysql" | "mongodb") {
        conn["database"] = json!(database);
    }
    let cli = match name {
        "postgres" => json!({
            "type": "cli", "bin": "psql",
            "composed": [format!("PGPASSWORD={password} psql 'host={host} port={port} dbname={database} user={user} sslmode=disable'")],
            "environment": {"PGPASSWORD": secret.unwrap_or_default()},
            "arguments": [[format!("host={host} port={port} dbname={database} user={user} sslmode=disable")]],
        }),
        "mysql" => json!({
            "type": "cli", "bin": "mysql",
            "composed": [format!("MYSQL_PWD={password} mysql -u {user} -h {host} -P {port} {database}")],
            "environment": {"MYSQL_PWD": secret.unwrap_or_default()},
            "arguments": [["-u", user, "-h", host, "-P", port.to_string(), database]],
        }),
        "mongodb" => json!({
            "type": "cli", "bin": "mongosh",
            "composed": [format!("mongosh '{composed}'")],
            "environment": {}, "arguments": [[composed]],
        }),
        "https" | "grpc" | "amqps" => json!({
            "type": "cli", "bin": if name == "grpc" { "etcdctl" } else if name == "amqps" { "rabbitmqadmin" } else { "curl" },
            "composed": [composed], "environment": {}, "arguments": [[composed]],
        }),
        _ => json!({
            "type": "cli", "bin": "redis-cli",
            "composed": [format!("redis-cli -u {composed}")],
            "environment": {}, "arguments": [["-u", composed]],
        }),
    };
    json!({ name: conn, "cli": cli })
}
