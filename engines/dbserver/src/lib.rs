#![forbid(unsafe_code)]
//! Data planes for managed database and cache servers. Control-plane facades describe the
//! instance; this engine gives it a real server to connect to: a local container started with
//! a Docker-compatible CLI (`MCLE_SIDECARS`), or an instance the user already runs
//! (`MCLE_EXTERNAL_<ENGINE>_URL`). With neither, facades keep their placeholder endpoints.

use mcle_runtime::container::{self, remove, run, run_input, CliBackend};
use mcle_sdk::traits::{ContainerSpec, ImageRef, PortMap};
use mcle_sdk::Host;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::OnceCell;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Engine {
    Postgres,
    Mysql,
    SqlServer,
    Redis,
    Memcached,
    /// Google's Bigtable emulator, serving gRPC.
    Bigtable,
    /// Google's Spanner emulator, serving gRPC.
    Spanner,
    /// The goccy BigQuery emulator, serving the REST API.
    Bigquery,
    /// OpenSearch with its security plugin off, serving HTTP.
    Opensearch,
    /// Apache ActiveMQ, serving OpenWire on its main port.
    Activemq,
    /// RabbitMQ with its management plugin, serving AMQP 0-9-1 on its main port.
    Rabbitmq,
    /// documentdb-local, serving the MongoDB wire protocol.
    Documentdb,
    /// ArcadeDB standing in for Neptune, serving Gremlin on its main port.
    Arcadedb,
}

impl Engine {
    pub const ALL: [Engine; 13] = [
        Engine::Postgres,
        Engine::Mysql,
        Engine::SqlServer,
        Engine::Redis,
        Engine::Memcached,
        Engine::Bigtable,
        Engine::Spanner,
        Engine::Bigquery,
        Engine::Opensearch,
        Engine::Activemq,
        Engine::Rabbitmq,
        Engine::Documentdb,
        Engine::Arcadedb,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Engine::Postgres => "postgres",
            Engine::Mysql => "mysql",
            Engine::SqlServer => "sqlserver",
            Engine::Redis => "redis",
            Engine::Memcached => "memcached",
            Engine::Bigtable => "bigtable",
            Engine::Spanner => "spanner",
            Engine::Bigquery => "bigquery",
            Engine::Opensearch => "opensearch",
            Engine::Activemq => "activemq",
            Engine::Rabbitmq => "rabbitmq",
            Engine::Documentdb => "documentdb",
            Engine::Arcadedb => "arcadedb",
        }
    }

    pub fn port(self) -> u16 {
        match self {
            Engine::Postgres => 5432,
            Engine::Mysql => 3306,
            Engine::SqlServer => 1433,
            Engine::Redis => 6379,
            Engine::Memcached => 11211,
            Engine::Bigtable => 8086,
            Engine::Spanner => 9010,
            Engine::Bigquery => 9050,
            Engine::Opensearch => 9200,
            Engine::Activemq => 61616,
            Engine::Rabbitmq => 5672,
            Engine::Documentdb => 10260,
            Engine::Arcadedb => 8182,
        }
    }

    fn env_name(self) -> String {
        self.name().to_ascii_uppercase()
    }
}

/// What the control plane asked for. `version` is the engine's own version string
/// (`16`, `8.0.36`, `2022`, `7.1`); empty fields take the engine's defaults.
#[derive(Clone, Debug)]
pub struct Spec {
    pub engine: Engine,
    pub version: String,
    pub user: String,
    pub password: String,
    pub database: String,
    /// Serve on the engine's standard port, for APIs that report only a host name.
    pub standard_port: bool,
    /// Redis and Valkey: a cluster of one node that serves every hash slot, for APIs whose
    /// clients speak the cluster protocol.
    pub cluster_mode: bool,
    /// OpenSearch: it runs in place of Elasticsearch, whose version `version` is.
    pub elasticsearch: bool,
    /// Further container ports to publish; [`DbServers::ports`] tells where.
    pub extra_ports: Vec<u16>,
    /// Keep the host ports across a restart, for servers whose clients are told them once.
    pub stable_ports: bool,
}

impl Spec {
    pub fn new(engine: Engine) -> Self {
        Spec {
            engine,
            version: String::new(),
            user: String::new(),
            password: String::new(),
            database: String::new(),
            standard_port: false,
            cluster_mode: false,
            elasticsearch: false,
            extra_ports: Vec::new(),
            stable_ports: false,
        }
    }
    /// Publishes `ports` as well, on host ports that a restart keeps.
    pub fn with_ports(mut self, ports: &[u16]) -> Self {
        self.extra_ports = ports.to_vec();
        self.stable_ports = true;
        self
    }
    pub fn stable_ports(mut self) -> Self {
        self.stable_ports = true;
        self
    }
    pub fn elasticsearch(mut self) -> Self {
        self.elasticsearch = true;
        self
    }
    pub fn cluster_mode(mut self) -> Self {
        self.cluster_mode = true;
        self
    }
    pub fn standard_port(mut self) -> Self {
        self.standard_port = true;
        self
    }
    pub fn version(mut self, v: impl Into<String>) -> Self {
        self.version = v.into();
        self
    }
    pub fn user(mut self, v: impl Into<String>) -> Self {
        self.user = v.into();
        self
    }
    pub fn password(mut self, v: impl Into<String>) -> Self {
        self.password = v.into();
        self
    }
    pub fn database(mut self, v: impl Into<String>) -> Self {
        self.database = v.into();
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
    /// True for a user-supplied instance, whose credentials are the user's own.
    pub external: bool,
}

struct Running {
    container: Option<String>,
    /// The loopback address reserved for a standard-port server.
    address: Option<u8>,
    endpoint: Endpoint,
    engine: Engine,
    /// SQL Server's sa password, used to run setup statements.
    admin: String,
    /// Container port to host port, for the main and extra ports.
    ports: BTreeMap<u16, u16>,
    /// The password of the login [`DbServers::set_redis_users`] keeps for itself.
    redis_admin: std::sync::OnceLock<String>,
}

type Slot = Arc<OnceCell<Running>>;

/// What [`DbServers::control`] does to a container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Start,
    Stop,
    Restart,
}

/// A login on an ActiveMQ broker.
#[derive(Clone, Debug)]
pub struct BrokerUser {
    pub name: String,
    pub password: String,
    pub groups: Vec<String>,
    /// Whether it may sign in to the web console.
    pub console: bool,
}

/// The root password of the ArcadeDB that stands in for Neptune. Neptune takes no password,
/// but ArcadeDB always asks for one; this is a fixed local default, not a secret.
pub const ARCADEDB_PASSWORD: &str = "mcle-neptune-local";

/// A login on a Redis or Valkey server.
#[derive(Clone, Debug)]
pub struct RedisUser {
    pub name: String,
    /// Hex SHA-256 of each password; empty for a login that needs none.
    pub password_hashes: Vec<String>,
    /// The words of the access string, such as `~app:*` and `+get`.
    pub access: Vec<String>,
}

const ADMIN_LOGIN: &str = "mcle-admin";

fn random_hex() -> Result<String, String> {
    let bytes: [u8; 16] = ring::rand::generate(&ring::rand::SystemRandom::new())
        .map_err(|_| "no random numbers".to_string())?
        .expose();
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The longest reply line, bulk string or array MCLE accepts from a server.
const RESP_LIMIT: usize = 64 * 1024;

/// A connection speaking the Redis protocol, for the few commands MCLE sends itself.
struct Resp(tokio::io::BufReader<TcpStream>);

impl Resp {
    async fn connect(host: &str, port: u16) -> Result<Resp, String> {
        let stream = TcpStream::connect((host, port))
            .await
            .map_err(|e| format!("cannot reach the server: {e}"))?;
        Ok(Resp(tokio::io::BufReader::new(stream)))
    }

    /// Sends one command and returns the strings of its reply. Errors name the command but
    /// none of its arguments, which may be credentials.
    async fn call(&mut self, args: &[&str]) -> Result<Vec<String>, String> {
        let what = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
        let what = if args.first() == Some(&"AUTH") {
            "AUTH".to_string()
        } else {
            what
        };
        let mut out = format!("*{}\r\n", args.len()).into_bytes();
        for a in args {
            out.extend_from_slice(format!("${}\r\n{a}\r\n", a.len()).as_bytes());
        }
        let exchange = async {
            self.0.write_all(&out).await.map_err(|e| e.to_string())?;
            let mut replies = Vec::new();
            let mut pending = 1usize;
            while pending > 0 {
                pending -= 1;
                let line = self.line().await?;
                let (kind, rest) = line.split_at_checked(1).ok_or("empty reply")?;
                let size = || {
                    rest.parse::<usize>()
                        .ok()
                        .filter(|n| *n <= RESP_LIMIT)
                        .ok_or("reply too large")
                };
                match kind {
                    "+" | ":" => replies.push(rest.to_string()),
                    "-" => {
                        // A server may quote what it was sent.
                        let code = rest.split_whitespace().next().unwrap_or("ERR");
                        return Err(format!("the server refused {what} ({code})"));
                    }
                    "$" => {
                        let mut body = vec![0; size()? + 2];
                        self.0
                            .read_exact(&mut body)
                            .await
                            .map_err(|e| e.to_string())?;
                        body.truncate(body.len() - 2);
                        replies.push(String::from_utf8_lossy(&body).into_owned());
                    }
                    "*" => {
                        pending = pending.saturating_add(size()?);
                        if pending > RESP_LIMIT {
                            return Err("reply too large".into());
                        }
                    }
                    _ => return Err("unexpected reply".into()),
                }
            }
            Ok(replies)
        };
        tokio::time::timeout(Duration::from_secs(10), exchange)
            .await
            .map_err(|_| format!("the server did not answer {what}"))?
    }

    async fn line(&mut self) -> Result<String, String> {
        let mut line = Vec::new();
        loop {
            let b = self.0.read_u8().await.map_err(|e| e.to_string())?;
            if b == b'\n' {
                break;
            }
            if line.len() >= RESP_LIMIT {
                return Err("reply too large".into());
            }
            line.push(b);
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        Ok(String::from_utf8_lossy(&line).into_owned())
    }
}

/// Gives a node started with `--cluster-enabled` every hash slot, announced at the address
/// clients reach it on.
async fn join_cluster(host: &str, port: u16, password: &str) -> Result<(), String> {
    let mut conn = Resp::connect(host, port).await?;
    if !password.is_empty() {
        conn.call(&["AUTH", password]).await?;
    }
    let number = port.to_string();
    conn.call(&["CONFIG", "SET", "cluster-announce-ip", host])
        .await?;
    conn.call(&["CONFIG", "SET", "cluster-announce-port", &number])
        .await?;
    let slots: Vec<String> = (0..16384).map(|n| n.to_string()).collect();
    let mut args = vec!["CLUSTER", "ADDSLOTS"];
    args.extend(slots.iter().map(String::as_str));
    conn.call(&args).await?;
    for _ in 0..100 {
        let info = conn.call(&["CLUSTER", "INFO"]).await?;
        if info.iter().any(|i| i.contains("cluster_state:ok")) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err("the node did not form a cluster".into())
}

/// What the user must know before a container with a proprietary licence, or with terms of its
/// own, starts.
pub fn licence_notice(engine: Engine, image: &str) -> Option<String> {
    match engine {
        Engine::SqlServer => Some(format!(
            "starting {image}: Microsoft's SQL Server licence applies, and MCLE accepts it for \
             you (ACCEPT_EULA=Y). The Developer edition is for development and testing only. \
             Terms: https://hub.docker.com/_/microsoft-mssql-server"
        )),
        Engine::Bigtable => Some(format!(
            "starting {image}: this is Google's Cloud CLI emulators image, and the terms of \
             its contents are Google's: https://cloud.google.com/terms/service-terms"
        )),
        _ => None,
    }
}

/// What the user must know when OpenSearch runs in place of Elasticsearch.
pub fn substitution_notice(spec: &Spec, image: &str) -> Option<String> {
    spec.elasticsearch.then(|| {
        format!(
            "starting {image} instead of Elasticsearch {}: MCLE serves Elasticsearch versions \
             with OpenSearch because of Elasticsearch's licence. Features may differ, and \
             Elastic's own clients from 7.14 refuse to connect: use an OpenSearch client or an \
             Elasticsearch client up to 7.13",
            spec.version
        )
    })
}

/// What the user must know when a server stands in for the service asked for.
pub fn stand_in_notice(engine: Engine, image: &str) -> Option<String> {
    (engine == Engine::Arcadedb).then(|| {
        format!(
            "starting {image}: ArcadeDB approximates Amazon Neptune. Its Gremlin and openCypher \
             implementations differ from Neptune's, it asks for a password (root) where Neptune \
             takes none, and it has no SPARQL, no /openCypher or /gremlin HTTP API and no bulk \
             loader"
        )
    })
}

/// Loopback addresses held by standard-port servers. They belong to the machine, so every
/// instance in the process takes them from one set.
static ADDRESSES: Mutex<BTreeSet<u8>> = Mutex::new(BTreeSet::new());

pub struct DbServers {
    cli: Option<PathBuf>,
    external: HashMap<Engine, Endpoint>,
    images: HashMap<Engine, String>,
    timeout: Duration,
    owner: String,
    live: Mutex<HashMap<String, Slot>>,
    /// Who an external server that only one owner may use serves.
    claims: Mutex<HashMap<Engine, String>>,
    /// One change of a server's logins at a time.
    logins: tokio::sync::Mutex<()>,
}

impl DbServers {
    /// The servers of `host`'s instance, configured from the environment on first use.
    pub fn of(host: &Host) -> Arc<DbServers> {
        host.extension(|| DbServers::from_env(|k| std::env::var(k).ok()))
    }

    /// Sets the servers of `host`'s instance; false if it already had them.
    pub fn install(host: &Host, servers: DbServers) -> bool {
        let mut installed = false;
        host.extension(|| {
            installed = true;
            servers
        });
        installed
    }

    /// The container CLI, when sidecars are enabled.
    pub fn cli(&self) -> Option<&std::path::Path> {
        self.cli.as_deref()
    }

    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> DbServers {
        let cli = container::cli_setting(get("MCLE_SIDECARS"));
        let mut external = HashMap::new();
        let mut images = HashMap::new();
        for e in Engine::ALL {
            let n = e.env_name();
            let url = get(&format!("MCLE_EXTERNAL_{n}_URL")).filter(|u| {
                // MCLE forwards requests to OpenSearch itself, and only over plain HTTP.
                let tls = e == Engine::Opensearch && u.starts_with("https:");
                if tls {
                    tracing::warn!(
                        "ignoring MCLE_EXTERNAL_{n}_URL: give an http:// URL; MCLE does not \
                         connect to OpenSearch over TLS"
                    );
                }
                !tls
            });
            if let Some(ep) = url.and_then(|u| parse_url(&u, e)) {
                external.insert(e, ep);
            }
            if let Some(img) = get(&format!("MCLE_SIDECAR_IMAGE_{n}")).filter(|s| !s.is_empty()) {
                images.insert(e, img);
            }
        }
        let timeout = get("MCLE_SIDECAR_TIMEOUT")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(300);
        DbServers {
            cli,
            external,
            images,
            timeout: Duration::from_secs(timeout),
            owner: std::process::id().to_string(),
            live: Mutex::new(HashMap::new()),
            claims: Mutex::new(HashMap::new()),
            logins: Default::default(),
        }
    }

    /// Whether instances of `engine` get a real server.
    pub fn active(&self, engine: Engine) -> bool {
        self.cli.is_some() || self.external.contains_key(&engine)
    }

    /// Whether `ensure` would have to start a new container for `key`, which takes the
    /// administrator password. A server loaded from a state snapshot has none until it is set.
    pub fn needs_password(&self, key: &str, engine: Engine) -> bool {
        self.cli.is_some() && !self.external.contains_key(&engine) && !self.lock().contains_key(key)
    }

    /// Starts (or returns) the server for `key`. `Ok(None)` means no backend serves this
    /// engine; callers then keep their placeholder endpoint.
    pub async fn ensure(&self, key: &str, spec: &Spec) -> Result<Option<Endpoint>, String> {
        if let Some(ep) = self.external.get(&spec.engine) {
            let mut ep = ep.clone();
            for (field, want) in [
                (&mut ep.user, &spec.user),
                (&mut ep.password, &spec.password),
                (&mut ep.database, &spec.database),
            ] {
                if field.is_empty() {
                    field.clone_from(want);
                }
            }
            return Ok(Some(ep));
        }
        let Some(cli) = &self.cli else {
            return Ok(None);
        };
        let slot = self.slot(key);
        let run = slot.get_or_try_init(|| self.start(cli, key, spec)).await?;
        // Released while it was starting: nothing else would stop this container.
        if !self.lock().get(key).is_some_and(|s| Arc::ptr_eq(s, &slot)) {
            if let Some(id) = &run.container {
                remove(cli, std::slice::from_ref(id)).await;
            }
            free(run.address);
            return Err(format!(
                "the {} server was stopped while starting",
                spec.engine.name()
            ));
        }
        Ok(Some(run.endpoint.clone()))
    }

    /// Stops the server for `key` once `alive` turns false, as when a reset or an expired
    /// sandbox drops the resource it serves. Ends when the server is stopped otherwise.
    pub fn release_when(self: &Arc<Self>, key: String, alive: impl Fn() -> bool + Send + 'static) {
        let Some(slot) = self.lock().get(&key).cloned() else {
            return;
        };
        let servers = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(200)).await;
                let Some(servers) = servers.upgrade() else {
                    return;
                };
                if !servers
                    .lock()
                    .get(&key)
                    .is_some_and(|s| Arc::ptr_eq(s, &slot))
                {
                    return;
                }
                if !alive() {
                    servers.release(&key).await;
                    return;
                }
            }
        });
    }

    /// Whether `owner` may use the user-supplied `engine` server, for engines that cannot keep
    /// two owners apart. The first to ask keeps it until the process stops.
    pub fn claim(&self, engine: Engine, owner: &str) -> bool {
        if !self.external.contains_key(&engine) {
            return true;
        }
        let mut claims = self.claims.lock().unwrap_or_else(|e| e.into_inner());
        claims.entry(engine).or_insert_with(|| owner.to_string()) == owner
    }

    /// Creates a database on the server started for `key`. Does nothing for user-supplied
    /// servers, engines without databases, or when no server was started.
    pub async fn create_database(&self, key: &str, name: &str) -> Result<(), String> {
        let (Some(cli), Some(slot)) = (&self.cli, self.lock().get(key).cloned()) else {
            return Ok(());
        };
        let Some(srv) = slot.get() else { return Ok(()) };
        let Some(id) = &srv.container else {
            return Ok(());
        };
        let ep = &srv.endpoint;
        let mut args = vec!["exec".to_string()];
        match srv.engine {
            Engine::Postgres => {
                let ident = name.replace('"', "\"\"");
                args.extend([id.clone(), "sh".into(), "-c".into(),
                    "psql -v ON_ERROR_STOP=1 -U \"$1\" -d postgres -tAc \"SELECT 1 FROM pg_database WHERE datname = '$2'\" | grep -q 1 || psql -v ON_ERROR_STOP=1 -U \"$1\" -d postgres -c \"CREATE DATABASE \\\"$3\\\"\"".into(),
                    "sh".into(), ep.user.clone(), name.replace('\'', "''"), ident]);
            }
            Engine::Mysql => {
                let ident = name.replace('`', "``");
                let mut sql = format!("CREATE DATABASE IF NOT EXISTS `{ident}`;");
                if ep.user != "root" {
                    sql.push_str(&format!(
                        " GRANT ALL ON `{ident}`.* TO '{}'@'%';",
                        ep.user.replace('\'', "''")
                    ));
                }
                return mysql(id, &ep.password, sql).run(cli).await;
            }
            Engine::SqlServer => {
                let ident = name.replace(']', "]]");
                let sql = format!(
                    "IF DB_ID(N'{}') IS NULL CREATE DATABASE [{ident}];",
                    name.replace('\'', "''")
                );
                return sqlcmd(id, &srv.admin, &sql).run(cli).await;
            }
            _ => return Ok(()),
        }
        run(cli, &args).await.map(|_| ())
    }

    /// Drops a database from the MySQL server started for `key`; other engines keep theirs.
    pub async fn drop_database(&self, key: &str, name: &str) -> Result<(), String> {
        let (Some(cli), Some(slot)) = (&self.cli, self.lock().get(key).cloned()) else {
            return Ok(());
        };
        let Some(srv) = slot.get() else { return Ok(()) };
        let (Some(id), Engine::Mysql) = (&srv.container, srv.engine) else {
            return Ok(());
        };
        let sql = format!("DROP DATABASE IF EXISTS `{}`;", name.replace('`', "``"));
        mysql(id, &srv.endpoint.password, sql).run(cli).await
    }

    /// Stops, starts or restarts the container of `key`, keeping its data, and waits for a
    /// started one to answer. Does nothing for user-supplied servers or when no server was
    /// started.
    pub async fn control(&self, key: &str, action: Control) -> Result<(), String> {
        let (Some(cli), Some(slot)) = (&self.cli, self.lock().get(key).cloned()) else {
            return Ok(());
        };
        let Some(srv) = slot.get() else { return Ok(()) };
        let Some(id) = &srv.container else {
            return Ok(());
        };
        let verb = match action {
            Control::Start => "start",
            Control::Stop => "stop",
            Control::Restart => "restart",
        };
        run(cli, &[verb.to_string(), id.clone()]).await?;
        if action == Control::Stop {
            return Ok(());
        }
        let deadline = tokio::time::Instant::now() + self.timeout;
        let port = srv
            .ports
            .get(&probe_port(srv.engine))
            .copied()
            .unwrap_or(srv.endpoint.port);
        while !probe(srv.engine, &srv.endpoint.host, port).await {
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "{} was not ready after {}s",
                    srv.engine.name(),
                    self.timeout.as_secs()
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Ok(())
    }

    /// Creates a login on the server started for `key`, or sets its password if it exists.
    /// Logins get full privileges. Does nothing for user-supplied servers, caches, or when no
    /// server was started.
    pub async fn create_user(&self, key: &str, user: &str, password: &str) -> Result<(), String> {
        let (Some(cli), Some(slot)) = (&self.cli, self.lock().get(key).cloned()) else {
            return Ok(());
        };
        let Some(srv) = slot.get() else { return Ok(()) };
        let Some(id) = &srv.container else {
            return Ok(());
        };
        let ep = &srv.endpoint;
        let lit = password.replace('\'', "''");
        let exec = match srv.engine {
            Engine::Postgres => {
                let ident = user.replace('"', "\"\"");
                let sql = format!(
                    "DO $mcle$ BEGIN CREATE ROLE \"{ident}\" LOGIN SUPERUSER PASSWORD '{lit}'; \
                     EXCEPTION WHEN duplicate_object THEN ALTER ROLE \"{ident}\" WITH LOGIN PASSWORD '{lit}'; \
                     END $mcle$;\n"
                );
                let command = [
                    "psql",
                    "-v",
                    "ON_ERROR_STOP=1",
                    "-U",
                    &ep.user,
                    "-d",
                    "postgres",
                ];
                Exec::new(id, None, &command, sql)
            }
            Engine::Mysql => {
                let u = format!("'{}'@'%'", user.replace('\'', "''"));
                let sql = format!(
                    "CREATE USER IF NOT EXISTS {u} IDENTIFIED BY '{lit}'; \
                     ALTER USER {u} IDENTIFIED BY '{lit}'; GRANT ALL ON *.* TO {u} WITH GRANT OPTION;"
                );
                mysql(id, &ep.password, sql)
            }
            Engine::SqlServer => {
                let login = user.replace(']', "]]");
                let name = user.replace('\'', "''");
                let sql = format!(
                    "IF NOT EXISTS (SELECT 1 FROM sys.sql_logins WHERE name = N'{name}') \
                     CREATE LOGIN [{login}] WITH PASSWORD = N'{lit}', CHECK_POLICY = OFF \
                     ELSE ALTER LOGIN [{login}] WITH PASSWORD = N'{lit}'; \
                     ALTER SERVER ROLE sysadmin ADD MEMBER [{login}];"
                );
                sqlcmd(id, &srv.admin, &sql)
            }
            _ => return Ok(()),
        };
        // A client quotes the statement it could not run.
        exec.run(cli).await.map_err(|e| match password {
            "" => e,
            secret => e.replace(&lit, "***").replace(secret, "***"),
        })
    }

    /// Makes the logins of the Redis or Valkey server started for `key` exactly `users`. The
    /// `default` login stays open to everyone when `open`, and is off otherwise. Passwords are
    /// given and sent as SHA-256 hashes. Does nothing for user-supplied servers or when no
    /// server was started.
    pub async fn set_redis_users(
        &self,
        key: &str,
        users: &[RedisUser],
        open: bool,
    ) -> Result<(), String> {
        if users.iter().any(|u| u.name == ADMIN_LOGIN) {
            return Err(format!("{ADMIN_LOGIN} is MCLE's own login"));
        }
        let _one = self.logins.lock().await;
        let Some(slot) = self.lock().get(key).cloned() else {
            return Ok(());
        };
        let Some(srv) = slot.get() else { return Ok(()) };
        if srv.container.is_none() || srv.engine != Engine::Redis {
            return Ok(());
        }
        let mut conn = Resp::connect(&srv.endpoint.host, srv.endpoint.port).await?;
        match srv.redis_admin.get() {
            Some(secret) => {
                conn.call(&["AUTH", ADMIN_LOGIN, secret]).await?;
            }
            None => {
                let secret = random_hex()?;
                let password = format!(">{secret}");
                conn.call(&[
                    "ACL",
                    "SETUSER",
                    ADMIN_LOGIN,
                    "reset",
                    "on",
                    &password,
                    "~*",
                    "&*",
                    "+@all",
                ])
                .await?;
                let _ = srv.redis_admin.set(secret.clone());
                conn.call(&["AUTH", ADMIN_LOGIN, &secret]).await?;
            }
        }
        for name in conn.call(&["ACL", "USERS"]).await? {
            let kept =
                name == "default" || name == ADMIN_LOGIN || users.iter().any(|u| u.name == name);
            if !kept {
                conn.call(&["ACL", "DELUSER", &name]).await?;
            }
        }
        for user in users {
            let hashes: Vec<String> = user
                .password_hashes
                .iter()
                .map(|h| format!("#{h}"))
                .collect();
            let mut args = vec!["ACL", "SETUSER", &user.name, "reset", "on"];
            if hashes.is_empty() {
                args.push("nopass");
            }
            args.extend(hashes.iter().map(String::as_str));
            args.extend(user.access.iter().map(String::as_str));
            conn.call(&args).await?;
        }
        let default: &[&str] = if open {
            &["on", "nopass", "~*", "&*", "+@all"]
        } else {
            &[]
        };
        if !users.iter().any(|u| u.name == "default") {
            // Also turns off the server's own password login.
            let mut args = vec!["ACL", "SETUSER", "default", "reset"];
            args.extend(default);
            conn.call(&args).await?;
        }
        Ok(())
    }

    /// Where each published container port of `key`'s server is, on the host.
    pub fn ports(&self, key: &str) -> BTreeMap<u16, u16> {
        let slot = self.lock().get(key).cloned();
        slot.and_then(|s| s.get().map(|r| r.ports.clone()))
            .unwrap_or_default()
    }

    /// Makes the logins of the ActiveMQ broker started for `key` exactly `users`, then restarts
    /// it. Does nothing for user-supplied servers or when no server was started.
    pub async fn set_activemq_users(&self, key: &str, users: &[BrokerUser]) -> Result<(), String> {
        let (Some(cli), Some(slot)) = (&self.cli, self.lock().get(key).cloned()) else {
            return Ok(());
        };
        let Some(srv) = slot.get() else { return Ok(()) };
        let Some(id) = &srv.container else {
            return Ok(());
        };
        let script = activemq_script(users)?;
        Exec::new(id, None, &["sh"], script)
            .run(cli)
            .await
            .map_err(|_| "could not write the broker's users".to_string())?;
        self.control(key, Control::Restart).await
    }

    /// Stops the server for `key`, if one was started.
    pub async fn release(&self, key: &str) {
        let slot = self.lock().remove(key);
        if let (Some(cli), Some(slot)) = (&self.cli, slot) {
            if let Some(r) = slot.get() {
                if let Some(id) = r.container.clone() {
                    remove(cli, &[id]).await;
                }
                free(r.address);
            }
        }
    }

    /// Stops every server started by this instance.
    pub async fn shutdown(&self) {
        let slots: Vec<Slot> = self.lock().drain().map(|(_, s)| s).collect();
        let ids: Vec<String> = slots
            .iter()
            .filter_map(|s| s.get().and_then(|r| r.container.clone()))
            .collect();
        if let (Some(cli), false) = (&self.cli, ids.is_empty()) {
            remove(cli, &ids).await;
        }
        for s in &slots {
            free(s.get().and_then(|r| r.address));
        }
    }

    /// Removes containers left behind by an emulator process that no longer runs. Fails when
    /// the container CLI cannot list containers.
    pub async fn reap_orphans(&self) -> Result<(), String> {
        let Some(cli) = &self.cli else { return Ok(()) };
        container::reap(cli, &self.owner).await
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Slot>> {
        self.live.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn slot(&self, key: &str) -> Slot {
        self.lock().entry(key.to_string()).or_default().clone()
    }

    async fn start(&self, cli: &PathBuf, key: &str, spec: &Spec) -> Result<Running, String> {
        let plan = plan(spec, self.images.get(&spec.engine).map(String::as_str));
        let port = spec.engine.port();
        let address = if spec.standard_port { reserve()? } else { None };
        let host = format!("127.0.0.{}", address.unwrap_or(1));
        let mut publish = Vec::new();
        for container in std::iter::once(port).chain(spec.extra_ports.iter().copied()) {
            let host_port = match (spec.standard_port, spec.stable_ports) {
                (true, _) => Some(container),
                (false, true) => Some(free_port()?),
                (false, false) => None,
            };
            publish.push(PortMap {
                container,
                host_ip: host.clone(),
                host_port,
            });
        }
        let started = self.launch(cli, key, spec, &plan, &host, publish).await;
        if started.is_err() {
            free(address);
        }
        let (id, ports) = started?;
        let host_port = ports.get(&port).copied().unwrap_or(port);
        Ok(Running {
            container: Some(id),
            address,
            engine: spec.engine,
            admin: plan.admin.clone(),
            redis_admin: Default::default(),
            ports,
            endpoint: Endpoint {
                host,
                port: host_port,
                user: plan.user,
                password: plan.password,
                database: spec.database.clone(),
                external: false,
            },
        })
    }

    async fn launch(
        &self,
        cli: &PathBuf,
        key: &str,
        spec: &Spec,
        plan: &Plan,
        host: &str,
        publish: Vec<PortMap>,
    ) -> Result<(String, BTreeMap<u16, u16>), String> {
        let container = ContainerSpec {
            image: ImageRef {
                reference: plan.image.clone(),
                auth: None,
            },
            entrypoint: plan.entrypoint.clone(),
            command: plan.args.clone(),
            env: plan.env.iter().cloned().collect(),
            labels: [("mcle.key".to_string(), key.to_string())].into(),
            ports: publish,
            ..Default::default()
        };
        for notice in [
            licence_notice(spec.engine, &plan.image),
            substitution_notice(spec, &plan.image),
        ]
        .into_iter()
        .flatten()
        {
            tracing::warn!("{notice}");
        }
        static TOLD: std::sync::Once = std::sync::Once::new();
        if let Some(notice) = stand_in_notice(spec.engine, &plan.image) {
            TOLD.call_once(|| tracing::warn!("{notice}"));
        }
        let backend = CliBackend::new(cli, self.owner.as_str());
        // OpenSearch's settings have dots in their names, which an environment file may not;
        // none of them is a secret.
        let id = if spec.engine == Engine::Opensearch {
            backend.start_with_env_arguments(&container).await?
        } else {
            backend.start(&container).await?
        };
        let ready = match self.wait(cli, &id, spec, plan, host).await {
            Ok(port) if spec.cluster_mode && spec.engine == Engine::Redis => {
                join_cluster(host, port, &plan.password)
                    .await
                    .map(|()| port)
            }
            ready => ready,
        };
        match ready {
            Ok(host_port) => {
                let mut ports = BTreeMap::from([(spec.engine.port(), host_port)]);
                for extra in &spec.extra_ports {
                    match backend.port(&id, *extra).await {
                        Ok(p) => ports.insert(*extra, p),
                        Err(e) => {
                            remove(cli, std::slice::from_ref(&id)).await;
                            return Err(e);
                        }
                    };
                }
                Ok((id, ports))
            }
            Err(e) => {
                remove(cli, std::slice::from_ref(&id)).await;
                Err(e)
            }
        }
    }

    async fn wait(
        &self,
        cli: &PathBuf,
        id: &str,
        spec: &Spec,
        plan: &Plan,
        host: &str,
    ) -> Result<u16, String> {
        let port = spec.engine.port();
        let backend = CliBackend::new(cli, self.owner.as_str());
        let host_port = backend.port(id, port).await?;
        let checked = match probe_port(spec.engine) {
            p if p == port => host_port,
            p => backend.port(id, p).await?,
        };
        let deadline = tokio::time::Instant::now() + self.timeout;
        let mut checks = 0u32;
        loop {
            if probe(spec.engine, host, checked).await {
                let Some(setup) = &plan.setup else {
                    return Ok(host_port);
                };
                let mut setup = setup.clone();
                // Where [`Exec::new`] put the id it did not have yet.
                if let Some(at) = setup.args.iter_mut().find(|a| a.is_empty()) {
                    *at = id.to_string();
                }
                if setup.run(cli).await.is_ok() {
                    return Ok(host_port);
                }
            }
            checks += 1;
            if checks.is_multiple_of(8) {
                let state = run(
                    cli,
                    &[
                        "inspect".into(),
                        "-f".into(),
                        "{{.State.Running}}".into(),
                        id.into(),
                    ],
                )
                .await
                .unwrap_or_default();
                if state.trim() == "false" {
                    let mut logs = backend.output(id, 20).await.unwrap_or_default();
                    for secret in [&plan.password, &plan.admin] {
                        if !secret.is_empty() {
                            logs = logs.replace(secret.as_str(), "***");
                        }
                    }
                    return Err(format!(
                        "{} container {} exited: {}",
                        spec.engine.name(),
                        plan.image,
                        logs.trim()
                    ));
                }
            }
            if tokio::time::Instant::now() >= deadline {
                let mut logs = backend.output(id, 20).await.unwrap_or_default();
                for secret in [&plan.password, &plan.admin] {
                    if !secret.is_empty() {
                        logs = logs.replace(secret.as_str(), "***");
                    }
                }
                return Err(format!(
                    "{} container {} was not ready after {}s: {}",
                    spec.engine.name(),
                    plan.image,
                    self.timeout.as_secs(),
                    logs.trim()
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
}

/// Reserves a loopback address other than 127.0.0.1. Only Linux routes all of 127/8.
fn reserve() -> Result<Option<u8>, String> {
    if !cfg!(target_os = "linux") {
        return Ok(None);
    }
    let mut used = ADDRESSES.lock().unwrap_or_else(|e| e.into_inner());
    let n = (2..=254u8)
        .find(|n| !used.contains(n))
        .ok_or("no free loopback address")?;
    used.insert(n);
    Ok(Some(n))
}

fn free(address: Option<u8>) {
    if let Some(n) = address {
        ADDRESSES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&n);
    }
}

/// The container port whose answer shows that the server is up.
fn probe_port(engine: Engine) -> u16 {
    match engine {
        // The HTTP listener starts after the Gremlin one.
        Engine::Arcadedb => 2480,
        e => e.port(),
    }
}

/// A host port that was free a moment ago.
fn free_port() -> Result<u16, String> {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .map_err(|e| format!("no free port: {e}"))
}

fn xml_attribute(v: &str) -> String {
    v.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Writes the broker's users and connectors into its configuration, starting from the image's own
/// files. The image listens for OpenWire alone; Amazon MQ serves these protocols.
fn activemq_script(users: &[BrokerUser]) -> Result<String, String> {
    let connectors: String = [
        ("openwire", "tcp", 61616),
        ("amqp", "amqp", 5672),
        ("stomp", "stomp", 61613),
        ("mqtt", "mqtt", 1883),
        ("ws", "ws", 61614),
    ]
    .iter()
    .map(|(name, scheme, port)| {
        format!(
            "<transportConnector name=\"{name}\" uri=\"{scheme}://0.0.0.0:{port}\
             ?maximumConnections=1000&amp;wireFormat.maxFrameSize=104857600\"/>\n"
        )
    })
    .collect();
    let mut xml = String::from("<plugins><simpleAuthenticationPlugin><users>\n");
    let (mut properties, mut admins) = (String::new(), Vec::new());
    for u in users {
        let values = [&u.name, &u.password]
            .into_iter()
            .chain(&u.groups)
            .cloned()
            .collect::<String>();
        // The configuration file expands `${...}`, and no escape stops it.
        if values.contains("${") || values.chars().any(char::is_control) {
            return Err(format!("the broker cannot take the login of {}", u.name));
        }
        xml.push_str(&format!(
            "<authenticationUser username=\"{}\" password=\"{}\" groups=\"{}\"/>\n",
            xml_attribute(&u.name),
            xml_attribute(&u.password),
            xml_attribute(&u.groups.join(",")),
        ));
        if u.console {
            properties.push_str(&format!(
                "{}={}\n",
                u.name,
                u.password.replace('\\', "\\\\")
            ));
            admins.push(u.name.clone());
        }
    }
    xml.push_str("</users></simpleAuthenticationPlugin></plugins>\n");
    Ok(format!(
        "set -e\ncd /opt/apache-activemq/conf\n\
         [ -f activemq.xml.mcle ] || cp activemq.xml activemq.xml.mcle\n\
         cat > mcle-users.xml <<'MCLE_END'\n{xml}MCLE_END\n\
         cat > users.properties <<'MCLE_END'\n{properties}MCLE_END\n\
         cat > groups.properties <<'MCLE_END'\nadmins={}\nMCLE_END\n\
         cat > mcle-connectors.xml <<'MCLE_END'\n{connectors}MCLE_END\n\
         awk 'function add(f) {{ while ((getline line < f) > 0) print line }}\n\
         /<\\/transportConnectors>/ {{ skip = 0 }}\n\
         /<\\/broker>/ {{ add(\"mcle-users.xml\") }}\n\
         !skip {{ print }}\n\
         /<transportConnectors>/ {{ add(\"mcle-connectors.xml\"); skip = 1 }}' \
         activemq.xml.mcle > activemq.xml\n",
        admins.join(",")
    ))
}

struct Plan {
    image: String,
    env: Vec<(String, String)>,
    /// Replaces the image's entrypoint; empty keeps it.
    entrypoint: Vec<String>,
    args: Vec<String>,
    /// Command run in the container once it answers, until it succeeds.
    setup: Option<Exec>,
    user: String,
    password: String,
    admin: String,
}

/// A command run in a container. Its arguments, which others on the machine can read, hold no
/// secret: a password goes in the CLI's environment, for `exec -e` to pass on, and a statement
/// holding one goes to standard input.
#[derive(Clone)]
struct Exec {
    args: Vec<String>,
    env: Option<(&'static str, String)>,
    input: String,
}

impl Exec {
    /// `secret` is the variable the command reads its password from, and its value.
    fn new(
        id: &str,
        secret: Option<(&'static str, &str)>,
        command: &[&str],
        input: String,
    ) -> Exec {
        let mut args: Vec<String> = ["exec", "-i"].map(String::from).to_vec();
        if let Some((variable, _)) = secret {
            args.extend(["-e", variable].map(String::from));
        }
        args.push(id.to_string());
        args.extend(command.iter().map(|c| c.to_string()));
        Exec {
            args,
            env: secret.map(|(variable, value)| (variable, value.to_string())),
            input,
        }
    }

    async fn run(&self, cli: &std::path::Path) -> Result<(), String> {
        let env: Vec<(&str, &str)> = self.env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        run_input(cli, &self.args, &env, &self.input)
            .await
            .map(|_| ())
    }
}

fn sqlcmd(id: &str, sa: &str, sql: &str) -> Exec {
    let command = [
        "/opt/mssql-tools18/bin/sqlcmd",
        "-C",
        "-b",
        "-S",
        "localhost",
        "-U",
        "sa",
    ];
    Exec::new(
        id,
        Some(("SQLCMDPASSWORD", sa)),
        &command,
        format!("{sql}\nGO\n"),
    )
}

fn mysql(id: &str, root: &str, sql: String) -> Exec {
    let command = ["mysql", "-uroot"];
    Exec::new(id, Some(("MYSQL_PWD", root)), &command, sql + "\n")
}

/// Starts Redis or Valkey with its password read from standard input, so that it is on no
/// command line. The image's entrypoint, where it has one, still drops root.
const REDIS_WITH_PASSWORD: &str = r#"s=redis-server
command -v valkey-server >/dev/null && s=valkey-server
e=
command -v docker-entrypoint.sh >/dev/null && e=docker-entrypoint.sh
exec $e $s - "$@" <<EOF
requirepass "$MCLE_REDIS_PASSWORD"
EOF"#;

/// `value` inside a double-quoted word of a Redis configuration file.
fn redis_quoted(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn numbers(v: &str) -> Vec<u32> {
    v.split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .collect()
}

/// The image, environment and arguments for a spec.
fn plan(spec: &Spec, image: Option<&str>) -> Plan {
    let n = numbers(&spec.version);
    let (major, minor) = (n.first().copied(), n.get(1).copied());
    let mut env: Vec<(String, String)> = Vec::new();
    let mut args = Vec::new();
    let mut entrypoint = Vec::new();
    let mut setup = None;
    let mut admin = String::new();
    let mut user = spec.user.clone();
    let mut password = spec.password.clone();
    let default_image = match spec.engine {
        Engine::Postgres => {
            if user.is_empty() {
                user = "postgres".into();
            }
            env.push(("POSTGRES_USER".into(), user.clone()));
            if password.is_empty() {
                env.push(("POSTGRES_HOST_AUTH_METHOD".into(), "trust".into()));
            } else {
                env.push(("POSTGRES_PASSWORD".into(), password.clone()));
            }
            if !spec.database.is_empty() {
                env.push(("POSTGRES_DB".into(), spec.database.clone()));
            }
            format!(
                "postgres:{}-alpine",
                major.filter(|m| *m >= 9).unwrap_or(16)
            )
        }
        Engine::Mysql => {
            if user.is_empty() {
                user = "root".into();
            }
            if password.is_empty() {
                env.push(("MYSQL_ALLOW_EMPTY_PASSWORD".into(), "yes".into()));
            } else {
                env.push(("MYSQL_ROOT_PASSWORD".into(), password.clone()));
                if user != "root" {
                    env.push(("MYSQL_USER".into(), user.clone()));
                    env.push(("MYSQL_PASSWORD".into(), password.clone()));
                }
            }
            if !spec.database.is_empty() {
                env.push(("MYSQL_DATABASE".into(), spec.database.clone()));
            }
            let tag = match (major, minor) {
                (Some(5), _) => "5.7".to_string(),
                (Some(8), Some(m)) if m >= 4 => "8.4".to_string(),
                (Some(m), _) if m >= 9 => "9".to_string(),
                _ => "8.0".to_string(),
            };
            format!("mysql:{tag}")
        }
        Engine::SqlServer => {
            if user.is_empty() {
                user = "sa".into();
            }
            // The sa password must meet SQL Server's complexity rules; the requested login is
            // created without a policy check so any password the control plane accepted works.
            let sa = format!(
                "Mcle!{:x}Aa1",
                std::process::id() as u64 * 7919 + now_nanos()
            );
            env.push(("ACCEPT_EULA".into(), "Y".into()));
            env.push(("MSSQL_SA_PASSWORD".into(), sa.clone()));
            if password.is_empty() {
                user = "sa".into();
                password.clone_from(&sa);
            }
            let login = user.replace(']', "]]");
            let pw = password.replace('\'', "''");
            let mut sql = if user.eq_ignore_ascii_case("sa") {
                format!("ALTER LOGIN [sa] WITH CHECK_POLICY = OFF; ALTER LOGIN [sa] WITH PASSWORD = N'{pw}';")
            } else {
                format!(
                    "CREATE LOGIN [{login}] WITH PASSWORD = N'{pw}', CHECK_POLICY = OFF; \
                     ALTER SERVER ROLE sysadmin ADD MEMBER [{login}];"
                )
            };
            if !spec.database.is_empty() {
                sql.push_str(&format!(
                    " CREATE DATABASE [{}];",
                    spec.database.replace(']', "]]")
                ));
            }
            if password != sa {
                // The container's id is known only once it runs.
                setup = Some(sqlcmd("", &sa, &sql));
            }
            admin = sa;
            let year = match major {
                Some(y @ (2017 | 2019)) => y,
                Some(14) => 2017,
                Some(15) => 2019,
                _ => 2022,
            };
            format!("mcr.microsoft.com/mssql/server:{year}-latest")
        }
        Engine::Redis => {
            if !password.is_empty() {
                env.push(("MCLE_REDIS_PASSWORD".into(), redis_quoted(&password)));
                entrypoint = ["sh", "-c", REDIS_WITH_PASSWORD, "sh"]
                    .map(String::from)
                    .to_vec();
            }
            if spec.cluster_mode {
                args.extend(["--cluster-enabled".into(), "yes".into()]);
            }
            match major {
                Some(m) if m < 7 => "redis:6.2-alpine".to_string(),
                Some(7) => "valkey/valkey:7.2-alpine".to_string(),
                _ => "valkey/valkey:8.0-alpine".to_string(),
            }
        }
        Engine::Memcached => {
            user.clear();
            password.clear();
            "memcached:1.6-alpine".to_string()
        }
        Engine::Bigtable => {
            args = [
                "gcloud",
                "beta",
                "emulators",
                "bigtable",
                "start",
                "--host-port=0.0.0.0:8086",
            ]
            .map(String::from)
            .to_vec();
            "gcr.io/google.com/cloudsdktool/google-cloud-cli:596.0.2-emulators".to_string()
        }
        Engine::Spanner => "gcr.io/cloud-spanner-emulator/emulator:1.5.63".to_string(),
        Engine::Bigquery => {
            // The one project this server holds.
            args = vec![format!("--project={}", spec.database)];
            "ghcr.io/goccy/bigquery-emulator:0.8.1".to_string()
        }
        Engine::Opensearch => {
            user.clear();
            password.clear();
            for (name, value) in [
                // One node, which also skips the checks that need host settings such as
                // vm.max_map_count.
                ("discovery.type", "single-node"),
                ("DISABLE_SECURITY_PLUGIN", "true"),
                ("DISABLE_INSTALL_DEMO_CONFIG", "true"),
                // A developer's disk may be fuller than the watermarks allow.
                ("cluster.routing.allocation.disk.threshold_enabled", "false"),
                ("OPENSEARCH_JAVA_OPTS", "-Xms512m -Xmx512m"),
            ] {
                env.push((name.into(), value.into()));
            }
            // Elasticsearch 7 clients check the version. OpenSearch 3 does not know the setting,
            // and an image the user named may be one.
            if spec.elasticsearch && image.is_none() {
                env.push((
                    "compatibility.override_main_response_version".into(),
                    "true".into(),
                ));
            }
            match major {
                _ if spec.elasticsearch => "opensearchproject/opensearch:2.19.9".to_string(),
                Some(2) => "opensearchproject/opensearch:2.19.9".to_string(),
                _ => "opensearchproject/opensearch:3.10.1".to_string(),
            }
        }
        // Its logins are written after it starts, by `set_activemq_users`.
        Engine::Activemq => "apache/activemq:5.19.13".to_string(),
        Engine::Rabbitmq => {
            env.push(("RABBITMQ_DEFAULT_USER".into(), user.clone()));
            env.push(("RABBITMQ_DEFAULT_PASS".into(), password.clone()));
            match major {
                Some(3) => "rabbitmq:3.13-management-alpine".to_string(),
                _ => "rabbitmq:4.2-management-alpine".to_string(),
            }
        }
        Engine::Documentdb => {
            for (name, value) in [
                ("USERNAME", user.as_str()),
                ("PASSWORD", password.as_str()),
                // The image reports usage to its project unless told not to.
                ("DOCUMENTDB_USAGE_TELEMETRY", "false"),
                ("NO_ANALYTICS", "1"),
                ("DO_NOT_TRACK", "1"),
                ("ENABLE_TELEMETRY", "false"),
            ] {
                env.push((name.into(), value.into()));
            }
            "ghcr.io/documentdb/documentdb/documentdb-local:pg17-1.3.0".to_string()
        }
        Engine::Arcadedb => {
            user = "root".into();
            password = ARCADEDB_PASSWORD.into();
            env.push((
                "ARCADEDB_SETTINGS".into(),
                format!(
                    "-Darcadedb.server.rootPassword={ARCADEDB_PASSWORD} \
                     -Darcadedb.server.defaultDatabases=graph[root] \
                     -Darcadedb.server.plugins=\
                     Gremlin:com.arcadedb.server.gremlin.GremlinServerPlugin,\
                     Bolt:com.arcadedb.bolt.BoltProtocolPlugin"
                ),
            ));
            "arcadedata/arcadedb:26.12.1".to_string()
        }
    };
    Plan {
        image: image.map(str::to_string).unwrap_or(default_image),
        env,
        entrypoint,
        args,
        setup,
        user,
        password,
        admin,
    }
}

fn now_nanos() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or_default()
}

/// Whether the server answers its own protocol; a published port accepts connections before
/// the server inside listens.
async fn probe(engine: Engine, host: &str, port: u16) -> bool {
    let attempt = async {
        let mut s = TcpStream::connect((host, port)).await.ok()?;
        let mut buf = [0u8; 64];
        match engine {
            Engine::Postgres => {
                s.write_all(&[0, 0, 0, 8, 0x04, 0xd2, 0x16, 0x2f])
                    .await
                    .ok()?;
                let n = s.read(&mut buf).await.ok()?;
                (n >= 1 && (buf[0] == b'N' || buf[0] == b'S')).then_some(())
            }
            Engine::Mysql => {
                let n = s.read(&mut buf).await.ok()?;
                (n >= 5).then_some(())
            }
            Engine::SqlServer => {
                // PRELOGIN with a VERSION option and terminator.
                let pkt = [
                    0x12, 0x01, 0x00, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x00, 0x06,
                    0xff, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                ];
                s.write_all(&pkt).await.ok()?;
                let n = s.read(&mut buf).await.ok()?;
                (n >= 1 && buf[0] == 0x04).then_some(())
            }
            Engine::Redis => {
                s.write_all(b"PING\r\n").await.ok()?;
                let n = s.read(&mut buf).await.ok()?;
                (n >= 1 && (buf[0] == b'+' || buf[0] == b'-')).then_some(())
            }
            Engine::Memcached => {
                s.write_all(b"version\r\n").await.ok()?;
                let n = s.read(&mut buf).await.ok()?;
                buf[..n].starts_with(b"VERSION").then_some(())
            }
            Engine::Bigtable | Engine::Spanner => {
                // The HTTP/2 preface and empty SETTINGS; a server answers with its SETTINGS.
                s.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\0\0\0\x04\0\0\0\0\0")
                    .await
                    .ok()?;
                let n = s.read(&mut buf).await.ok()?;
                (n >= 4 && buf[3] == 0x04).then_some(())
            }
            Engine::Opensearch => {
                s.write_all(
                    b"GET /_cluster/health HTTP/1.1\r\nHost: opensearch\r\nConnection: close\r\n\r\n",
                )
                .await
                .ok()?;
                let n = s.read(&mut buf).await.ok()?;
                buf[..n].starts_with(b"HTTP/1.1 200").then_some(())
            }
            Engine::Activemq => {
                // The broker speaks first, with its OpenWire format.
                let mut seen = Vec::new();
                while !seen.windows(8).any(|w| w == b"ActiveMQ") && seen.len() < 64 {
                    let n = s.read(&mut buf).await.ok()?;
                    if n == 0 {
                        return None;
                    }
                    seen.extend_from_slice(&buf[..n]);
                }
                seen.windows(8).any(|w| w == b"ActiveMQ").then_some(())
            }
            Engine::Rabbitmq => {
                // The protocol header; the answer is a Connection.Start method frame.
                s.write_all(b"AMQP\0\0\x09\x01").await.ok()?;
                let n = s.read(&mut buf).await.ok()?;
                (n >= 1 && buf[0] == 1).then_some(())
            }
            Engine::Documentdb => {
                s.write_all(&mongo_hello()).await.ok()?;
                s.read_exact(&mut buf[..16]).await.ok()?;
                // The reply is an OP_MSG.
                (buf[12..16] == 2013u32.to_le_bytes()).then_some(())
            }
            Engine::Arcadedb => {
                s.write_all(
                    b"GET /api/v1/ready HTTP/1.1\r\nHost: arcadedb\r\nConnection: close\r\n\r\n",
                )
                .await
                .ok()?;
                let n = s.read(&mut buf).await.ok()?;
                buf[..n].starts_with(b"HTTP/1.1 204").then_some(())
            }
            Engine::Bigquery => {
                s.write_all(b"GET / HTTP/1.1\r\nHost: emulator\r\nConnection: close\r\n\r\n")
                    .await
                    .ok()?;
                let n = s.read(&mut buf).await.ok()?;
                buf[..n].starts_with(b"HTTP/").then_some(())
            }
        }
    };
    matches!(
        tokio::time::timeout(Duration::from_secs(2), attempt).await,
        Ok(Some(()))
    )
}

/// `{hello: 1, $db: "admin"}` as an OP_MSG, which a server answers before any sign-in.
fn mongo_hello() -> Vec<u8> {
    let mut doc = Vec::new();
    doc.extend_from_slice(b"\x10hello\0\x01\0\0\0");
    doc.extend_from_slice(b"\x02$db\0\x06\0\0\0admin\0\0");
    let mut body = (doc.len() as u32 + 4).to_le_bytes().to_vec();
    body.extend(doc);
    let mut out = (16 + 5 + body.len() as u32).to_le_bytes().to_vec();
    // Request id, response to, OP_MSG, flag bits and a body section.
    for word in [1u32, 0, 2013, 0] {
        out.extend(word.to_le_bytes());
    }
    out.push(0);
    out.extend(body);
    out
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parses `scheme://[user[:password]@]host[:port][/database][?…]`.
pub fn parse_url(url: &str, engine: Engine) -> Option<Endpoint> {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let (auth_host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (auth, hostport) = match auth_host.rsplit_once('@') {
        Some((a, h)) => (Some(a), h),
        None => (None, auth_host),
    };
    let (user, password) = match auth {
        Some(a) => match a.split_once(':') {
            Some((u, p)) => (decode(u), decode(p)),
            None => (decode(a), String::new()),
        },
        None => (String::new(), String::new()),
    };
    let (host, port) = if let Some(h) = hostport.strip_prefix('[') {
        let (h, p) = h.split_once(']')?;
        (h.to_string(), p.strip_prefix(':').unwrap_or_default())
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p),
            None => (hostport.to_string(), ""),
        }
    };
    if host.is_empty() {
        return None;
    }
    let port = if port.is_empty() {
        engine.port()
    } else {
        port.parse().ok()?
    };
    Some(Endpoint {
        host,
        port,
        user,
        password,
        database: decode(path),
        external: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_restricted_images_need_a_licence_notice() {
        for e in Engine::ALL {
            let notice = licence_notice(e, "registry/image:1");
            let restricted = matches!(e, Engine::SqlServer | Engine::Bigtable);
            assert_eq!(notice.is_some(), restricted);
            assert!(notice.is_none_or(|n| n.contains("registry/image:1")));
        }
    }

    #[test]
    fn elasticsearch_runs_as_opensearch_and_says_so() {
        let spec = Spec::new(Engine::Opensearch).version("8.15");
        assert_eq!(substitution_notice(&spec, "i"), None);
        let spec = spec.elasticsearch();
        let notice = substitution_notice(&spec, "i").unwrap();
        assert!(notice.contains("starting i instead of Elasticsearch 8.15"));
        let overrides = |p: &Plan| p.env.iter().any(|(k, _)| k.starts_with("compatibility."));
        let p = plan(&spec, None);
        assert_eq!(p.image, "opensearchproject/opensearch:2.19.9");
        assert!(overrides(&p) && !overrides(&plan(&spec, Some("my/opensearch:3"))));
    }

    #[test]
    fn urls() {
        let ep = parse_url(
            "postgres://app:p%40ss@db.local:6543/main?sslmode=off",
            Engine::Postgres,
        )
        .unwrap();
        assert_eq!(
            (
                ep.host.as_str(),
                ep.port,
                ep.user.as_str(),
                ep.password.as_str(),
                ep.database.as_str()
            ),
            ("db.local", 6543, "app", "p@ss", "main")
        );
        let ep = parse_url("redis://localhost", Engine::Redis).unwrap();
        assert_eq!((ep.port, ep.user.as_str()), (6379, ""));
        assert_eq!(
            parse_url("mysql://[::1]:3307", Engine::Mysql).unwrap().host,
            "::1"
        );
        assert!(parse_url("redis://:x@", Engine::Redis).is_none());
    }

    #[test]
    fn images() {
        let img = |e, v: &str| plan(&Spec::new(e).version(v), None).image;
        assert_eq!(img(Engine::Postgres, "15.4"), "postgres:15-alpine");
        assert_eq!(img(Engine::Postgres, ""), "postgres:16-alpine");
        assert_eq!(img(Engine::Mysql, "8.0.36"), "mysql:8.0");
        assert_eq!(img(Engine::Mysql, "8.4"), "mysql:8.4");
        assert_eq!(img(Engine::Mysql, "5.7.44"), "mysql:5.7");
        assert_eq!(
            img(Engine::SqlServer, "15.0"),
            "mcr.microsoft.com/mssql/server:2019-latest"
        );
        assert_eq!(img(Engine::Redis, "6.2.6"), "redis:6.2-alpine");
        assert_eq!(img(Engine::Redis, "7.1"), "valkey/valkey:7.2-alpine");
        assert_eq!(img(Engine::Redis, "8"), "valkey/valkey:8.0-alpine");
        assert!(img(Engine::Bigtable, "").ends_with("-emulators"));
        assert_eq!(
            img(Engine::Opensearch, "2.17"),
            "opensearchproject/opensearch:2.19.9"
        );
        assert_eq!(
            img(Engine::Opensearch, ""),
            "opensearchproject/opensearch:3.10.1"
        );
        let p = plan(&Spec::new(Engine::Bigquery).database("p"), None);
        assert_eq!(p.args, ["--project=p"]);
        let p = plan(
            &Spec::new(Engine::Redis).password("tok"),
            Some("my/redis:1"),
        );
        assert_eq!(
            (p.image.as_str(), p.args.join(" ")),
            ("my/redis:1", String::new())
        );
        assert!(p
            .env
            .contains(&("MCLE_REDIS_PASSWORD".into(), "tok".into())));
        assert_eq!(redis_quoted("a\"b\\c\n"), "a\\\"b\\\\c\\n");
        // No password a caller chose is in an argument of the container or of its setup.
        for engine in Engine::ALL {
            let p = plan(&Spec::new(engine).user("app").password("Secr3t-pw"), None);
            let setup = p.setup.map(|s| s.args).unwrap_or_default();
            let words = p.entrypoint.iter().chain(&p.args).chain(&setup);
            assert!(
                words.into_iter().all(|w| !w.contains("Secr3t")),
                "{engine:?}"
            );
        }
        let p = plan(
            &Spec::new(Engine::Mysql)
                .user("app")
                .password("pw")
                .database("d"),
            None,
        );
        assert!(p.env.contains(&("MYSQL_USER".into(), "app".into())));
        assert!(p.env.contains(&("MYSQL_DATABASE".into(), "d".into())));
    }

    #[test]
    fn broker_and_database_images() {
        let plan_of =
            |e, v: &str| plan(&Spec::new(e).version(v).user("app").password("pw-12"), None);
        assert_eq!(
            plan_of(Engine::Activemq, "5.18").image,
            "apache/activemq:5.19.13"
        );
        assert_eq!(
            plan_of(Engine::Rabbitmq, "3.13").image,
            "rabbitmq:3.13-management-alpine"
        );
        assert_eq!(
            plan_of(Engine::Rabbitmq, "").image,
            "rabbitmq:4.2-management-alpine"
        );
        let p = plan_of(Engine::Documentdb, "5.0.0");
        assert_eq!(
            p.image,
            "ghcr.io/documentdb/documentdb/documentdb-local:pg17-1.3.0"
        );
        for (name, value) in [
            ("DOCUMENTDB_USAGE_TELEMETRY", "false"),
            ("NO_ANALYTICS", "1"),
            ("DO_NOT_TRACK", "1"),
            ("USERNAME", "app"),
            ("PASSWORD", "pw-12"),
        ] {
            assert!(p.env.contains(&(name.into(), value.into())), "{name}");
        }
        assert!(p.args.is_empty() && p.entrypoint.is_empty());
        let p = plan_of(Engine::Arcadedb, "");
        assert_eq!(p.image, "arcadedata/arcadedb:26.12.1");
        assert_eq!(
            (p.user.as_str(), p.password.as_str()),
            ("root", ARCADEDB_PASSWORD)
        );
        assert!(stand_in_notice(Engine::Arcadedb, "i").is_some());
        assert!(stand_in_notice(Engine::Documentdb, "i").is_none());
    }

    #[test]
    fn broker_users_are_escaped_and_not_expanded() {
        let user = |password: &str| BrokerUser {
            name: "app".into(),
            password: password.into(),
            groups: vec!["g".into()],
            console: true,
        };
        let script = activemq_script(&[user("a<b&\"c")]).unwrap();
        assert!(
            script.contains("password=\"a&lt;b&amp;&quot;c\""),
            "{script}"
        );
        assert!(script.contains("admins=app\n"));
        assert!(script.contains("uri=\"stomp://0.0.0.0:61613?"), "{script}");
        assert!(activemq_script(&[user("x${y}")]).is_err());
        assert!(activemq_script(&[user("x\ny")]).is_err());
    }

    #[tokio::test]
    async fn external_and_off() {
        let s = DbServers::from_env(|k| {
            (k == "MCLE_EXTERNAL_POSTGRES_URL").then(|| "postgres://u:p@h:1/d".to_string())
        });
        assert!(s.active(Engine::Postgres) && !s.active(Engine::Redis));
        let ep = s
            .ensure("k", &Spec::new(Engine::Postgres).user("other"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (ep.host.as_str(), ep.user.as_str(), ep.external),
            ("h", "u", true)
        );
        let ep = DbServers::from_env(|k| {
            (k == "MCLE_EXTERNAL_REDIS_URL").then(|| "redis://h".to_string())
        })
        .ensure("k", &Spec::new(Engine::Redis).password("tok"))
        .await
        .unwrap()
        .unwrap();
        assert_eq!(ep.password, "tok");
        assert_eq!(s.ensure("k", &Spec::new(Engine::Redis)).await, Ok(None));
    }

    /// A stand-in container CLI whose containers answer as Redis on any loopback address.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn instances_share_loopback_addresses_but_not_containers() {
        let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut b = [0u8; 64];
                    if s.read(&mut b).await.is_ok() {
                        let _ = s.write_all(b"+PONG\r\n").await;
                    }
                });
            }
        });
        let dir = std::env::temp_dir().join(format!("mcle-dbserver-two-{}", now_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("log");
        let cli = dir.join("docker");
        stand_in(
            &cli,
            format!(
                "#!/bin/sh\necho \"$@\" >> {log}\ncase \"$1\" in\n  run) echo c$$ ;;\n  port) echo 127.0.0.1:{port} ;;\n  ps) echo 'mine {pid}' ;;\nesac\n",
                log = log.display(),
                pid = std::process::id()
            ),
        );
        let cli_path = cli.display().to_string();
        let new = || DbServers::from_env(|k| (k == "MCLE_SIDECARS").then(|| cli_path.clone()));
        let (a, b) = (new(), new());
        let spec = Spec::new(Engine::Redis).standard_port();
        let first = a.ensure("sb/cache/x", &spec).await.unwrap().unwrap();
        let second = b.ensure("sb/cache/x", &spec).await.unwrap().unwrap();
        assert_ne!(first.host, second.host);
        a.reap_orphans().await.unwrap();
        a.shutdown().await;
        let calls = std::fs::read_to_string(&log).unwrap();
        let removed: Vec<&str> = calls.lines().filter(|l| l.starts_with("rm ")).collect();
        assert_eq!(removed.len(), 1, "{calls}");
        assert!(!removed[0].contains("mine"));
        b.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Writes an executable script. Another test may start a process while it is open for
    /// writing, and until that process has started the script fails with "Text file busy".
    #[cfg(unix)]
    fn stand_in(path: &std::path::Path, script: String) {
        use std::os::unix::fs::PermissionsExt;
        let (first, rest) = script.split_once('\n').unwrap();
        let guarded = format!("{first}\n[ \"$1\" = stand-in-ready ] && exit\n{rest}");
        std::fs::write(path, guarded).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let busy = std::io::ErrorKind::ExecutableFileBusy;
        while std::process::Command::new(path)
            .arg("stand-in-ready")
            .status()
            .is_err_and(|e| e.kind() == busy)
        {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A server released while it starts leaves no container behind.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_release_during_the_start_removes_the_container() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (seen, mut asked) = tokio::sync::mpsc::unbounded_channel();
        let (answer, answered) = tokio::sync::watch::channel(false);
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let (seen, mut answered) = (seen.clone(), answered.clone());
                tokio::spawn(async move {
                    let mut b = [0u8; 64];
                    if s.read(&mut b).await.is_ok() {
                        let _ = seen.send(());
                        let _ = answered.wait_for(|a| *a).await;
                        let _ = s.write_all(b"+PONG\r\n").await;
                    }
                });
            }
        });
        let dir = std::env::temp_dir().join(format!("mcle-dbserver-race-{}", now_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("log");
        let cli = dir.join("docker");
        stand_in(
            &cli,
            format!(
                "#!/bin/sh\necho \"$@\" >> {log}\ncase \"$1\" in\n  run) echo c0ffee ;;\n  port) echo 127.0.0.1:{port} ;;\nesac\n",
                log = log.display(),
            ),
        );
        let cli_path = cli.display().to_string();
        let s = Arc::new(DbServers::from_env(|k| {
            (k == "MCLE_SIDECARS").then(|| cli_path.clone())
        }));
        let starting = s.clone();
        let task =
            tokio::spawn(async move { starting.ensure("k", &Spec::new(Engine::Redis)).await });
        tokio::time::timeout(Duration::from_secs(20), asked.recv())
            .await
            .expect("the server was never asked");
        s.release("k").await;
        answer.send(true).unwrap();
        assert!(task.await.unwrap().is_err());
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(calls.lines().any(|l| l == "rm -f -v c0ffee"), "{calls}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A stand-in container CLI that reports a port where the test serves the Redis protocol.
    #[cfg(unix)]
    #[tokio::test]
    async fn container_lifecycle() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut b = [0u8; 64];
                    if s.read(&mut b).await.is_ok() {
                        let _ = s.write_all(b"+PONG\r\n").await;
                    }
                });
            }
        });
        let dir = std::env::temp_dir().join(format!("mcle-dbserver-{}", now_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("log");
        let cli = dir.join("docker");
        stand_in(
            &cli,
            format!(
                "#!/bin/sh\necho \"$@\" >> {log}\ncase \"$1\" in\n  run) echo c0ffee\n    for a; do case \"$a\" in --env-file=*) cat \"${{a#--env-file=}}\" >> {log}.env ;; esac; done ;;\n  port) echo 127.0.0.1:{port} ;;\n  ps) echo 'dead1 999999999'; echo 'mine {pid}'; echo 'far1 999999999 elsewhere/pid:[1]' ;;\nesac\n",
                log = log.display(),
                pid = std::process::id()
            ),
        );
        let cli_path = cli.display().to_string();
        let s = DbServers::from_env(|k| (k == "MCLE_SIDECARS").then(|| cli_path.clone()));
        let spec = Spec::new(Engine::Redis).version("7.1").password("tok");
        let ep = s.ensure("sb/cache/a", &spec).await.unwrap().unwrap();
        assert_eq!(
            (ep.host.as_str(), ep.port, ep.external),
            ("127.0.0.1", port, false)
        );
        assert_eq!(s.ensure("sb/cache/a", &spec).await.unwrap().unwrap(), ep);
        s.release("sb/cache/a").await;
        s.reap_orphans().await.unwrap();
        let calls = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = calls.lines().collect();
        assert_eq!(lines.iter().filter(|l| l.starts_with("run ")).count(), 1);
        assert!(
            lines[0].contains("mcle.key=sb/cache/a") && lines[0].contains("-p 127.0.0.1::6379")
        );
        assert!(!calls.contains("tok"), "{calls}");
        assert!(calls.contains("--entrypoint=sh") && calls.contains("exec $e $s -"));
        let env = std::fs::read_to_string(dir.join("log.env")).unwrap();
        assert!(env.lines().any(|l| l == "MCLE_REDIS_PASSWORD=tok"), "{env}");
        assert!(
            !calls.contains("far1"),
            "another machine's container: {calls}"
        );
        assert!(lines.contains(&"rm -f -v c0ffee"));
        assert!(lines.contains(&"rm -f -v dead1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Passwords are given to the client on standard input or in its environment.
    #[cfg(unix)]
    #[tokio::test]
    async fn statements_holding_a_password_are_not_arguments() {
        let dir = std::env::temp_dir().join(format!("mcle-dbserver-stdin-{}", now_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        let (log, input, env) = (dir.join("log"), dir.join("in"), dir.join("env"));
        let cli = dir.join("docker");
        stand_in(
            &cli,
            format!(
                "#!/bin/sh\necho \"$@\" >> {}\ncat >> {}\necho \"$MYSQL_PWD$SQLCMDPASSWORD\" >> {}\n",
                log.display(),
                input.display(),
                env.display()
            ),
        );
        for exec in [
            mysql(
                "c1",
                "r00t-pw",
                "ALTER USER a IDENTIFIED BY 'n3w-pw';".into(),
            ),
            sqlcmd("c1", "r00t-pw", "ALTER LOGIN a WITH PASSWORD = 'n3w-pw';"),
        ] {
            exec.run(&cli).await.unwrap();
        }
        let read = |p| std::fs::read_to_string(p).unwrap();
        let log = read(&log);
        assert!(!log.contains("-pw"), "{log}");
        assert!(
            log.starts_with("exec -i -e MYSQL_PWD c1 mysql -uroot\n"),
            "{log}"
        );
        assert_eq!(read(&input).matches("n3w-pw").count(), 2);
        assert!(read(&input).ends_with("\nGO\n"));
        assert_eq!(read(&env), "r00t-pw\nr00t-pw\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
