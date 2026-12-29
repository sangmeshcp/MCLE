//! Kafka protocol server over the log engine. Topics are logs keyed `kafka/{topic}`.

mod admin;
mod check;
mod group;
pub mod topics;

use bytes::{Bytes, BytesMut};
use group::{Coordinator, JoinRequest};
use kafka_protocol::messages::*;
use kafka_protocol::protocol::{Decodable, Encodable, StrBytes};
use kafka_protocol::records::{
    Compression, Record, RecordBatchDecoder, RecordBatchEncoder, RecordEncodeOptions, TimestampType,
};
use mcle_engine_log::{Config, LogEngine, LogError, NewRecord};
use mcle_sdk::{Host, SandboxId, WireServer};
use serde_json::{json, Map, Value};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use time::OffsetDateTime;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio::time::Instant;

/// The prefix of a topic's log in the log engine.
pub const PREFIX: &str = "kafka/";
const MAX_FRAME: i32 = 100 * 1024 * 1024;
const DEFAULT_RETENTION_SECS: u64 = 7 * 86400;
const TOPIC_OPERATIONS: i32 = 0b1101_1111_1000;
const CLUSTER_OPERATIONS: i32 = 0b1_1111_1010_0000;
const MECHANISMS: [&str; 2] = ["PLAIN", "OAUTHBEARER"];

const NONE: i16 = 0;
const OFFSET_OUT_OF_RANGE: i16 = 1;
const CORRUPT_MESSAGE: i16 = 2;
const UNKNOWN_TOPIC_OR_PARTITION: i16 = 3;
const INVALID_TOPIC: i16 = 17;
const UNSUPPORTED_SASL_MECHANISM: i16 = 33;
const ILLEGAL_SASL_STATE: i16 = 34;
const UNSUPPORTED_VERSION: i16 = 35;
const TOPIC_ALREADY_EXISTS: i16 = 36;
const INVALID_PARTITIONS: i16 = 37;
const INVALID_CONFIG: i16 = 40;
const INVALID_REQUEST: i16 = 42;
const UNSUPPORTED_COMPRESSION_TYPE: i16 = 76;

/// Maps a SASL user name (e.g. a sandbox access key) to a sandbox.
pub type Resolver = Arc<dyn Fn(&str) -> Option<SandboxId> + Send + Sync>;

/// Where the listener of one host accepts clients.
#[derive(Clone)]
pub struct Listening {
    pub address: String,
    /// The same port also takes TLS.
    pub tls: bool,
}

/// Listeners by the state store of the host they serve, which tells servers in one process
/// apart.
static LISTENING: Mutex<Vec<(usize, Listening)>> = Mutex::new(Vec::new());

fn host_key(host: &Host) -> usize {
    Arc::as_ptr(&host.state).cast::<()>() as usize
}

/// The listener serving `host`, for control planes that hand out its address.
pub fn listening(host: &Host) -> Option<Listening> {
    let key = host_key(host);
    let all = LISTENING.lock().unwrap_or_else(|p| p.into_inner());
    all.iter()
        .rev()
        .find(|(k, _)| *k == key)
        .map(|(_, l)| l.clone())
}

pub struct KafkaServer {
    host: Host,
    resolve: Option<Resolver>,
    tls: Option<tokio_rustls::TlsAcceptor>,
    advertised: Option<String>,
    outage: Option<Outage>,
}

/// Whether the broker is down for a request: `(API name, SASL user)`.
pub type Outage = Arc<dyn Fn(&str, &str) -> bool + Send + Sync>;

impl KafkaServer {
    pub fn new(host: &Host) -> Self {
        KafkaServer {
            host: host.clone(),
            resolve: None,
            tls: None,
            advertised: None,
            outage: None,
        }
    }

    pub fn with_resolver(mut self, r: Resolver) -> Self {
        self.resolve = Some(r);
        self
    }

    /// Drops the connection of each request `outage` answers true to.
    pub fn with_outage(mut self, outage: Outage) -> Self {
        self.outage = Some(outage);
        self
    }

    /// Serves TLS on the same port; a connection is TLS when it opens with a handshake record.
    pub fn with_tls(mut self, a: tokio_rustls::TlsAcceptor) -> Self {
        self.tls = Some(a);
        self
    }

    /// Host name given to clients in Metadata and FindCoordinator, instead of the local address
    /// each connection arrived on.
    pub fn with_advertised_host(mut self, h: String) -> Self {
        self.advertised = Some(h);
        self
    }
}

impl Inspector for KafkaServer {
    fn containers(&self, sb: &SandboxId) -> Vec<Container> {
        LogEngine::new(&self.host)
            .list(sb, PREFIX)
            .into_iter()
            .map(|(key, _)| {
                let name = key.strip_prefix(PREFIX).unwrap_or(&key).to_string();
                Container::new(None, "kafka", ContainerKind::Stream, name, key)
            })
            .collect()
    }

    fn messages(&self, sb: &SandboxId, id: &str, limit: usize) -> Vec<InspectedMessage> {
        LogEngine::new(&self.host).inspect(sb, id, limit)
    }
}

#[async_trait::async_trait]
impl WireServer for KafkaServer {
    fn inspector(&self) -> Option<&dyn Inspector> {
        Some(self)
    }

    fn name(&self) -> &'static str {
        "kafka"
    }

    fn default_port(&self) -> u16 {
        9092
    }

    async fn serve(&self, listener: std::net::TcpListener) -> Result<(), String> {
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let local = listener.local_addr().map_err(|e| e.to_string())?;
        let at = self
            .advertised
            .clone()
            .unwrap_or_else(|| local.ip().to_string());
        LISTENING.lock().unwrap_or_else(|p| p.into_inner()).push((
            host_key(&self.host),
            Listening {
                address: format!("{at}:{}", local.port()),
                tls: self.tls.is_some(),
            },
        ));
        let l = tokio::net::TcpListener::from_std(listener).map_err(|e| e.to_string())?;
        let broker = Arc::new(Broker {
            logs: LogEngine::new(&self.host),
            groups: Coordinator::new(),
            appended: Notify::new(),
            producers: AtomicI64::new(1000),
            resolve: self.resolve.clone(),
            tls: self.tls.clone(),
            advertised: self.advertised.clone(),
            outage: self.outage.clone(),
        });
        loop {
            match l.accept().await {
                Ok((s, _)) => {
                    let b = broker.clone();
                    tokio::spawn(async move {
                        if let Err(e) = b.connection(s).await {
                            tracing::debug!(error = %e, "kafka connection closed");
                        }
                    });
                }
                Err(e) => {
                    tracing::warn!(error = %e, "kafka accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }
}

struct Broker {
    logs: LogEngine,
    groups: Coordinator,
    appended: Notify,
    producers: AtomicI64,
    resolve: Option<Resolver>,
    tls: Option<tokio_rustls::TlsAcceptor>,
    advertised: Option<String>,
    outage: Option<Outage>,
}

struct Session {
    sb: SandboxId,
    host: String,
    port: i32,
    mechanism: Option<String>,
    raw_sasl: bool,
    /// The SASL user, empty before authentication.
    user: String,
}

fn s(v: &str) -> StrBytes {
    StrBytes::from_string(v.to_string())
}

fn topic(v: &str) -> TopicName {
    TopicName(s(v))
}

fn key(t: &str) -> String {
    format!("{PREFIX}{t}")
}

/// The log of the topic `t`.
pub fn topic_log(t: &str) -> String {
    key(t)
}

/// A topic's stored configuration, for control planes that manage topics of the listener.
pub fn topic_config(configs: &Map<String, Value>) -> Result<Config, String> {
    admin::checked(configs)
}

pub fn valid_topic(t: &str) -> bool {
    !t.is_empty()
        && t.len() <= 249
        && t != "."
        && t != ".."
        && t.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

fn log_code(e: &LogError) -> i16 {
    match e {
        LogError::OffsetOutOfRange { .. } => OFFSET_OUT_OF_RANGE,
        LogError::NoSuchLog | LogError::NoSuchPartition => UNKNOWN_TOPIC_OR_PARTITION,
        LogError::Closed | LogError::Store(_) => INVALID_REQUEST,
    }
}

/// The producer's record timestamp, or the arrival time when it sent none.
fn stamp(meta: &Value, arrival: OffsetDateTime) -> i64 {
    meta["ts"]
        .as_i64()
        .filter(|t| *t >= 0)
        .unwrap_or((arrival.unix_timestamp_nanos() / 1_000_000) as i64)
}

/// The versions served per API; ranges stop before topic-ID-only request shapes.
fn supported(k: ApiKey) -> Option<(i16, i16)> {
    Some(match k {
        ApiKey::Produce => (3, 9),
        ApiKey::Fetch => (4, 12),
        ApiKey::ListOffsets => (1, 7),
        ApiKey::Metadata => (0, 12),
        ApiKey::OffsetCommit => (2, 8),
        ApiKey::OffsetFetch => (1, 8),
        ApiKey::FindCoordinator => (0, 4),
        ApiKey::JoinGroup => (0, 7),
        ApiKey::Heartbeat => (0, 4),
        ApiKey::LeaveGroup => (0, 4),
        ApiKey::SyncGroup => (0, 5),
        ApiKey::ListGroups => (0, 4),
        ApiKey::SaslHandshake => (0, 1),
        ApiKey::ApiVersions => (0, 3),
        ApiKey::CreateTopics => (2, 7),
        ApiKey::DeleteTopics => (1, 6),
        ApiKey::InitProducerId => (0, 4),
        ApiKey::SaslAuthenticate => (0, 2),
        ApiKey::DescribeConfigs => (1, 4),
        ApiKey::AlterConfigs => (0, 2),
        ApiKey::CreatePartitions => (0, 3),
        ApiKey::IncrementalAlterConfigs => (0, 1),
        _ => return None,
    })
}

fn api_versions(code: i16) -> ApiVersionsResponse {
    let mut r = ApiVersionsResponse::default();
    r.error_code = code;
    r.api_keys = ApiKey::iter()
        .filter_map(|k| {
            let (min, max) = supported(k)?;
            let mut v = ApiVersion::default();
            v.api_key = k as i16;
            v.min_version = min;
            v.max_version = max;
            Some(v)
        })
        .collect();
    r
}

fn encode(corr: i32, k: ApiKey, version: i16, resp: &ResponseKind) -> Option<BytesMut> {
    let mut buf = BytesMut::new();
    let mut h = ResponseHeader::default();
    h.correlation_id = corr;
    h.encode(&mut buf, k.response_header_version(version))
        .ok()?;
    if let Err(e) = resp.encode(&mut buf, version) {
        tracing::warn!(api = ?k, version, error = %e, "kafka response encoding failed");
        return None;
    }
    Some(buf)
}

impl Broker {
    async fn connection(self: Arc<Self>, s: TcpStream) -> std::io::Result<()> {
        let _ = s.set_nodelay(true);
        let local = s.local_addr()?;
        let mut sess = Session {
            sb: SandboxId::default(),
            host: self
                .advertised
                .clone()
                .unwrap_or_else(|| local.ip().to_string()),
            port: i32::from(local.port()),
            mechanism: None,
            raw_sasl: false,
            user: String::new(),
        };
        let mut first = [0u8; 1];
        if s.peek(&mut first).await? == 1 && first[0] == 0x16 {
            if let Some(tls) = self.tls.clone() {
                let t = tls.accept(s).await?;
                return self.session(t, &mut sess).await;
            }
        }
        self.session(s, &mut sess).await
    }

    async fn session<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        mut s: S,
        sess: &mut Session,
    ) -> std::io::Result<()> {
        loop {
            let len = match s.read_i32().await {
                Ok(n) => n,
                Err(_) => return Ok(()),
            };
            if !(0..=MAX_FRAME).contains(&len) {
                return Ok(());
            }
            // Grown as bytes arrive, so a claimed length alone reserves little.
            let mut buf = Vec::new();
            (&mut s).take(len as u64).read_to_end(&mut buf).await?;
            if buf.len() != len as usize {
                return Ok(());
            }
            if sess.raw_sasl {
                sess.raw_sasl = false;
                if self.authenticate(sess, &buf).is_err() {
                    return Ok(());
                }
                s.write_all(&0i32.to_be_bytes()).await?;
                s.flush().await?;
                continue;
            }
            let Some(out) = self.request(sess, Bytes::from(buf)).await? else {
                continue;
            };
            s.write_all(&(out.len() as i32).to_be_bytes()).await?;
            s.write_all(&out).await?;
            s.flush().await?;
        }
    }

    /// Ok(None) means no response is due (acks=0 produce); Err closes the connection.
    async fn request(&self, sess: &mut Session, mut b: Bytes) -> std::io::Result<Option<BytesMut>> {
        let bad = || std::io::Error::new(std::io::ErrorKind::InvalidData, "bad kafka request");
        if b.len() < 8 {
            return Err(bad());
        }
        let raw_key = i16::from_be_bytes([b[0], b[1]]);
        let version = i16::from_be_bytes([b[2], b[3]]);
        let corr = i32::from_be_bytes([b[4], b[5], b[6], b[7]]);
        let k = ApiKey::try_from(raw_key).map_err(|_| bad())?;
        if self
            .outage
            .as_ref()
            .is_some_and(|down| down(&format!("{k:?}"), &sess.user))
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "injected broker outage",
            ));
        }
        let Some((min, max)) = supported(k) else {
            return Err(bad());
        };
        if k == ApiKey::ApiVersions && version > max {
            let r = ResponseKind::ApiVersions(api_versions(UNSUPPORTED_VERSION));
            return Ok(encode(corr, k, 0, &r));
        }
        if version < min || version > max {
            return Err(bad());
        }
        check::request(k, version, &b).map_err(|_| bad())?;
        RequestHeader::decode(&mut b, k.request_header_version(version)).map_err(|_| bad())?;
        let req = RequestKind::decode(k, &mut b, version).map_err(|_| bad())?;
        let Some(resp) = self.dispatch(sess, req, version).await else {
            return Ok(None);
        };
        Ok(encode(corr, k, version, &resp))
    }

    async fn dispatch(
        &self,
        sess: &mut Session,
        req: RequestKind,
        version: i16,
    ) -> Option<ResponseKind> {
        let sb = sess.sb.clone();
        Some(match req {
            RequestKind::ApiVersions(_) => ResponseKind::ApiVersions(api_versions(NONE)),
            RequestKind::SaslHandshake(r) => {
                let mut out = SaslHandshakeResponse::default();
                out.mechanisms = MECHANISMS.iter().map(|m| s(m)).collect();
                if MECHANISMS.contains(&r.mechanism.as_str()) {
                    sess.mechanism = Some(r.mechanism.to_string());
                    sess.raw_sasl = version == 0;
                } else {
                    out.error_code = UNSUPPORTED_SASL_MECHANISM;
                }
                ResponseKind::SaslHandshake(out)
            }
            RequestKind::SaslAuthenticate(r) => {
                let mut out = SaslAuthenticateResponse::default();
                if let Err(e) = self.authenticate(sess, &r.auth_bytes) {
                    out.error_code = ILLEGAL_SASL_STATE;
                    out.error_message = Some(s(&e));
                }
                ResponseKind::SaslAuthenticate(out)
            }
            RequestKind::Metadata(r) => ResponseKind::Metadata(self.metadata(sess, r, version)),
            RequestKind::CreateTopics(r) => {
                ResponseKind::CreateTopics(self.create_topics(&sb, r, version))
            }
            RequestKind::DeleteTopics(r) => ResponseKind::DeleteTopics(self.delete_topics(&sb, r)),
            RequestKind::DescribeConfigs(r) => {
                ResponseKind::DescribeConfigs(self.describe_configs(&sb, r))
            }
            RequestKind::AlterConfigs(r) => ResponseKind::AlterConfigs(self.alter_configs(&sb, r)),
            RequestKind::IncrementalAlterConfigs(r) => {
                ResponseKind::IncrementalAlterConfigs(self.incremental_alter_configs(&sb, r))
            }
            RequestKind::CreatePartitions(r) => {
                ResponseKind::CreatePartitions(self.create_partitions(&sb, r))
            }
            RequestKind::Produce(r) => {
                let acks = r.acks;
                let out = self.produce(&sb, r, version);
                if acks == 0 {
                    return None;
                }
                ResponseKind::Produce(out)
            }
            RequestKind::Fetch(r) => ResponseKind::Fetch(self.fetch(&sb, r, version).await),
            RequestKind::ListOffsets(r) => {
                ResponseKind::ListOffsets(self.list_offsets(&sb, r, version))
            }
            RequestKind::FindCoordinator(r) => {
                let mut out = FindCoordinatorResponse::default();
                if version < 4 {
                    out.node_id = BrokerId(0);
                    out.host = s(&sess.host);
                    out.port = sess.port;
                }
                out.coordinators = r
                    .coordinator_keys
                    .into_iter()
                    .map(|k| {
                        let mut c = Coordinator_::default();
                        c.key = k;
                        c.node_id = BrokerId(0);
                        c.host = s(&sess.host);
                        c.port = sess.port;
                        c
                    })
                    .collect();
                ResponseKind::FindCoordinator(out)
            }
            RequestKind::JoinGroup(r) => ResponseKind::JoinGroup(self.join(&sb, r, version).await),
            RequestKind::SyncGroup(r) => {
                let mut out = SyncGroupResponse::default();
                let assignments = r
                    .assignments
                    .into_iter()
                    .map(|a| (a.member_id.to_string(), a.assignment.to_vec()))
                    .collect();
                match self
                    .groups
                    .sync(
                        (sb.0.clone(), r.group_id.0.to_string()),
                        &r.member_id,
                        r.generation_id,
                        assignments,
                    )
                    .await
                {
                    Ok((protocol, ptype, a)) => {
                        if version >= 5 {
                            out.protocol_name = protocol.map(|p| s(&p));
                            out.protocol_type = Some(s(&ptype));
                        }
                        out.assignment = Bytes::from(a);
                    }
                    Err(e) => out.error_code = e,
                }
                ResponseKind::SyncGroup(out)
            }
            RequestKind::Heartbeat(r) => {
                let mut out = HeartbeatResponse::default();
                out.error_code = self.groups.heartbeat(
                    (sb.0.clone(), r.group_id.0.to_string()),
                    &r.member_id,
                    r.generation_id,
                );
                ResponseKind::Heartbeat(out)
            }
            RequestKind::LeaveGroup(r) => {
                let k = (sb.0.clone(), r.group_id.0.to_string());
                let mut out = LeaveGroupResponse::default();
                if version < 3 {
                    out.error_code = self.groups.leave(k, &r.member_id);
                } else {
                    out.members = r
                        .members
                        .into_iter()
                        .map(|m| {
                            let mut mr = MemberResponse::default();
                            mr.error_code = self.groups.leave(k.clone(), &m.member_id);
                            mr.member_id = m.member_id;
                            mr.group_instance_id = m.group_instance_id;
                            mr
                        })
                        .collect();
                }
                ResponseKind::LeaveGroup(out)
            }
            RequestKind::ListGroups(_) => {
                let mut out = ListGroupsResponse::default();
                out.groups = self
                    .groups
                    .list(&sb.0)
                    .into_iter()
                    .map(|(id, ptype, state)| {
                        let mut g = ListedGroup::default();
                        g.group_id = GroupId(s(&id));
                        g.protocol_type = s(&ptype);
                        if version >= 4 {
                            g.group_state = s(state);
                        }
                        g
                    })
                    .collect();
                ResponseKind::ListGroups(out)
            }
            RequestKind::OffsetCommit(r) => ResponseKind::OffsetCommit(self.commit(&sb, r)),
            RequestKind::OffsetFetch(r) => {
                ResponseKind::OffsetFetch(self.offset_fetch(&sb, r, version))
            }
            RequestKind::InitProducerId(_) => {
                let mut out = InitProducerIdResponse::default();
                out.producer_id = ProducerId(self.producers.fetch_add(1, Ordering::Relaxed));
                out.producer_epoch = 0;
                ResponseKind::InitProducerId(out)
            }
            _ => return None,
        })
    }

    fn authenticate(&self, sess: &mut Session, bytes: &[u8]) -> Result<(), String> {
        match sess.mechanism.as_deref() {
            Some("PLAIN") => {
                let parts: Vec<&[u8]> = bytes.split(|b| *b == 0).collect();
                if parts.len() != 3 {
                    return Err("malformed PLAIN token".into());
                }
                let user = String::from_utf8_lossy(parts[1]).to_string();
                sess.user.clone_from(&user);
                let authz = String::from_utf8_lossy(parts[0]).to_string();
                if let Some(r) = &self.resolve {
                    if let Some(sb) = r(&user).or_else(|| r(&authz)) {
                        sess.sb = sb;
                    }
                }
                Ok(())
            }
            Some("OAUTHBEARER") => Ok(()),
            _ => Err("no SASL handshake".into()),
        }
    }

    fn topics(&self, sb: &SandboxId) -> Vec<String> {
        self.logs
            .list(sb, PREFIX)
            .into_iter()
            .filter_map(|(k, _)| k.strip_prefix(PREFIX).map(str::to_string))
            .collect()
    }

    fn create(&self, sb: &SandboxId, name: &str, partitions: i32, cfg: Config) -> i16 {
        if !valid_topic(name) {
            return INVALID_TOPIC;
        }
        let n = if partitions == -1 { 1 } else { partitions };
        // The log is built with one entry per partition.
        if n <= 0 || n > 10_000 {
            return INVALID_PARTITIONS;
        }
        match self
            .logs
            .create(sb, &key(name), vec![Value::Null; n as usize], cfg)
        {
            Ok(true) => NONE,
            Ok(false) => TOPIC_ALREADY_EXISTS,
            Err(e) => log_code(&e),
        }
    }

    // There are no Kafka ACLs, so every operation is authorized. Bits are Kafka's AclOperation codes:
    // read 3, write 4, create 5, delete 6, alter 7, describe 8, cluster action 9, describe configs
    // 10, alter configs 11, idempotent write 12. Token operations (13, 14) are left out because
    // delegation tokens are not served.
    fn metadata(&self, sess: &Session, r: MetadataRequest, version: i16) -> MetadataResponse {
        let sb = &sess.sb;
        let mut names: Vec<String> = match r.topics {
            Some(ts) if !(version == 0 && ts.is_empty()) => ts
                .into_iter()
                .filter_map(|t| t.name.map(|n| n.0.to_string()))
                .collect(),
            _ => self.topics(sb),
        };
        // A name asked for twice is answered once, so repeats cannot multiply the response.
        let mut seen = std::collections::HashSet::new();
        names.retain(|n| seen.insert(n.clone()));
        let mut out = MetadataResponse::default();
        let mut b = MetadataResponseBroker::default();
        b.node_id = BrokerId(0);
        b.host = s(&sess.host);
        b.port = sess.port;
        out.brokers = vec![b];
        if version >= 2 {
            out.cluster_id = Some(s("mcle"));
        }
        if version >= 1 {
            out.controller_id = BrokerId(0);
        }
        if r.include_cluster_authorized_operations {
            out.cluster_authorized_operations = CLUSTER_OPERATIONS;
        }
        let include_topic_ops = r.include_topic_authorized_operations;
        out.topics = names
            .into_iter()
            .map(|name| {
                let mut t = MetadataResponseTopic::default();
                t.name = Some(topic(&name));
                let k = key(&name);
                if !self.logs.exists(sb, &k) {
                    t.error_code = if !valid_topic(&name) {
                        INVALID_TOPIC
                    } else if r.allow_auto_topic_creation {
                        self.create(sb, &name, -1, admin::config(Map::new()))
                    } else {
                        UNKNOWN_TOPIC_OR_PARTITION
                    };
                    if t.error_code != NONE {
                        return t;
                    }
                }
                let n = self.logs.partitions(sb, &k).map(|p| p.len()).unwrap_or(0);
                t.partitions = (0..n as i32)
                    .map(|i| {
                        let mut p = MetadataResponsePartition::default();
                        p.partition_index = i;
                        p.leader_id = BrokerId(0);
                        if version >= 7 {
                            p.leader_epoch = 0;
                        }
                        p.replica_nodes = vec![BrokerId(0)];
                        p.isr_nodes = vec![BrokerId(0)];
                        p
                    })
                    .collect();
                if include_topic_ops {
                    t.topic_authorized_operations = TOPIC_OPERATIONS;
                }
                t
            })
            .collect();
        out
    }

    fn create_topics(
        &self,
        sb: &SandboxId,
        r: CreateTopicsRequest,
        version: i16,
    ) -> CreateTopicsResponse {
        let mut out = CreateTopicsResponse::default();
        out.topics = r
            .topics
            .into_iter()
            .map(|t| {
                let name = t.name.0.to_string();
                // Settings MCLE does not know are dropped, as they were before it kept any.
                let set: Map<String, Value> = t
                    .configs
                    .iter()
                    .filter(|c| admin::known(&c.name))
                    .filter_map(|c| Some((c.name.to_string(), json!(c.value.as_deref()?))))
                    .collect();
                let partitions = if t.num_partitions == -1 && !t.assignments.is_empty() {
                    t.assignments.len() as i32
                } else {
                    t.num_partitions
                };
                let mut res = CreatableTopicResult::default();
                res.name = t.name;
                res.error_code = if r.validate_only {
                    if self.logs.exists(sb, &key(&name)) {
                        TOPIC_ALREADY_EXISTS
                    } else if !valid_topic(&name) {
                        INVALID_TOPIC
                    } else {
                        NONE
                    }
                } else {
                    self.create(sb, &name, partitions, admin::config(set))
                };
                if version >= 5 {
                    res.num_partitions = if partitions == -1 { 1 } else { partitions };
                    res.replication_factor = 1;
                }
                res
            })
            .collect();
        out
    }

    fn delete_topics(&self, sb: &SandboxId, r: DeleteTopicsRequest) -> DeleteTopicsResponse {
        let names: Vec<TopicName> = r
            .topic_names
            .into_iter()
            .chain(r.topics.into_iter().filter_map(|t| t.name))
            .collect();
        let mut out = DeleteTopicsResponse::default();
        out.responses = names
            .into_iter()
            .map(|n| {
                let mut d = DeletableTopicResult::default();
                d.error_code = if self.logs.remove(sb, &key(&n.0)) {
                    NONE
                } else {
                    UNKNOWN_TOPIC_OR_PARTITION
                };
                d.name = Some(n);
                d
            })
            .collect();
        out
    }

    fn produce(&self, sb: &SandboxId, r: ProduceRequest, version: i16) -> ProduceResponse {
        let mut out = ProduceResponse::default();
        out.responses = r
            .topic_data
            .into_iter()
            .map(|td| {
                let name = td.name.0.to_string();
                let mut tr = TopicProduceResponse::default();
                tr.partition_responses = td
                    .partition_data
                    .into_iter()
                    .map(|pd| {
                        let mut pr = PartitionProduceResponse::default();
                        pr.index = pd.index;
                        pr.log_append_time_ms = -1;
                        match self.append(sb, &name, pd.index, pd.records) {
                            Ok((base, start)) => {
                                pr.base_offset = base;
                                if version >= 5 {
                                    pr.log_start_offset = start;
                                }
                            }
                            Err(code) => {
                                pr.error_code = code;
                                pr.base_offset = -1;
                            }
                        }
                        pr
                    })
                    .collect();
                tr.name = td.name;
                tr
            })
            .collect();
        self.appended.notify_waiters();
        out
    }

    fn append(
        &self,
        sb: &SandboxId,
        name: &str,
        p: i32,
        records: Option<Bytes>,
    ) -> Result<(i64, i64), i16> {
        let k = key(name);
        let parts = self.logs.partitions(sb, &k).map_err(|e| log_code(&e))?;
        if p < 0 || p as usize >= parts.len() {
            return Err(UNKNOWN_TOPIC_OR_PARTITION);
        }
        let mut buf = records.unwrap_or_default();
        check::batches(&buf).map_err(|e| match e {
            check::BadBatch::Compressed => UNSUPPORTED_COMPRESSION_TYPE,
            check::BadBatch::Corrupt => CORRUPT_MESSAGE,
        })?;
        let sets = RecordBatchDecoder::decode_all(&mut buf).map_err(|_| CORRUPT_MESSAGE)?;
        let batch: Vec<NewRecord> = sets
            .into_iter()
            .flat_map(|s| s.records)
            .filter(|r| !r.control)
            .map(|r| NewRecord {
                key: r.key.map(|k| k.to_vec()),
                meta: json!({"ts": r.timestamp, "null": r.value.is_none()}),
                value: r.value.map(|v| v.to_vec()).unwrap_or_default(),
                headers: r
                    .headers
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v.map(|v| v.to_vec()).unwrap_or_default()))
                    .collect(),
                time: None,
            })
            .collect();
        if batch.is_empty() {
            let part = &parts[p as usize];
            return Ok((part.next as i64, part.start as i64));
        }
        let (offsets, _) = self
            .logs
            .append(sb, &k, p as u32, batch)
            .map_err(|e| log_code(&e))?;
        let start = self
            .logs
            .partitions(sb, &k)
            .ok()
            .and_then(|ps| ps.get(p as usize).map(|x| x.start as i64))
            .unwrap_or(0);
        Ok((offsets[0] as i64, start))
    }

    async fn fetch(&self, sb: &SandboxId, r: FetchRequest, version: i16) -> FetchResponse {
        let deadline =
            Instant::now() + Duration::from_millis(r.max_wait_ms.clamp(0, 10_000) as u64);
        let min = r.min_bytes.max(1) as usize;
        loop {
            let notified = self.appended.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let (out, size, failed) = self.fetch_once(sb, &r, version);
            if size >= min || failed || Instant::now() >= deadline {
                return out;
            }
            let _ = tokio::time::timeout_at(deadline, notified).await;
        }
    }

    fn fetch_once(
        &self,
        sb: &SandboxId,
        r: &FetchRequest,
        version: i16,
    ) -> (FetchResponse, usize, bool) {
        let mut total = 0usize;
        let mut failed = false;
        let mut budget = if r.max_bytes > 0 {
            r.max_bytes as usize
        } else {
            usize::MAX
        };
        let mut out = FetchResponse::default();
        out.responses = r
            .topics
            .iter()
            .map(|t| {
                let k = key(&t.topic.0);
                let parts = self.logs.partitions(sb, &k).ok();
                let mut tr = FetchableTopicResponse::default();
                tr.topic = t.topic.clone();
                tr.partitions = t
                    .partitions
                    .iter()
                    .map(|fp| {
                        let mut pd = PartitionData::default();
                        pd.partition_index = fp.partition;
                        pd.aborted_transactions = Some(Vec::new());
                        pd.preferred_read_replica = BrokerId(-1);
                        let Some(part) = parts.as_ref().and_then(|ps| {
                            usize::try_from(fp.partition).ok().and_then(|i| ps.get(i))
                        }) else {
                            pd.error_code = UNKNOWN_TOPIC_OR_PARTITION;
                            pd.high_watermark = -1;
                            pd.last_stable_offset = -1;
                            failed = true;
                            return pd;
                        };
                        pd.high_watermark = part.next as i64;
                        pd.last_stable_offset = part.next as i64;
                        if version >= 5 {
                            pd.log_start_offset = part.start as i64;
                        }
                        if fp.fetch_offset < 0 {
                            pd.error_code = OFFSET_OUT_OF_RANGE;
                            failed = true;
                            return pd;
                        }
                        let limit = (fp.partition_max_bytes.max(1) as usize).min(budget);
                        match self.read(sb, &k, fp.partition as u32, fp.fetch_offset as u64, limit)
                        {
                            Ok((bytes, size)) => {
                                total += size;
                                budget = budget.saturating_sub(size);
                                pd.records = Some(bytes);
                            }
                            Err(e) => {
                                pd.error_code = log_code(&e);
                                failed = true;
                            }
                        }
                        pd
                    })
                    .collect();
                tr
            })
            .collect();
        (out, total, failed)
    }

    fn read(
        &self,
        sb: &SandboxId,
        k: &str,
        p: u32,
        offset: u64,
        limit: usize,
    ) -> Result<(Bytes, usize), LogError> {
        let batch = self.logs.read(sb, k, p, offset, 1000)?;
        let mut size = 0usize;
        let mut records = Vec::new();
        for r in batch.records {
            let len = 70
                + r.key.as_ref().map_or(0, Vec::len)
                + r.value.len()
                + r.headers
                    .iter()
                    .map(|(k, v)| k.len() + v.len())
                    .sum::<usize>();
            if !records.is_empty() && size + len > limit {
                break;
            }
            size += len;
            let mut rec = Record {
                transactional: false,
                control: false,
                delete_horizon: false,
                partition_leader_epoch: 0,
                producer_id: -1,
                producer_epoch: -1,
                timestamp_type: TimestampType::Creation,
                offset: r.offset as i64,
                sequence: -1,
                timestamp: stamp(&r.meta, r.time),
                key: r.key.map(Bytes::from),
                value: (r.meta["null"] != Value::Bool(true)).then(|| Bytes::from(r.value)),
                headers: Default::default(),
            };
            for (hk, hv) in r.headers {
                rec.headers.insert(s(&hk), Some(Bytes::from(hv)));
            }
            records.push(rec);
        }
        if records.is_empty() {
            return Ok((Bytes::new(), 0));
        }
        let mut buf = BytesMut::new();
        RecordBatchEncoder::encode(
            &mut buf,
            &records,
            &RecordEncodeOptions {
                version: 2,
                compression: Compression::None,
            },
        )
        .map_err(|e| LogError::Store(e.to_string()))?;
        Ok((buf.freeze(), size))
    }

    fn list_offsets(
        &self,
        sb: &SandboxId,
        r: ListOffsetsRequest,
        version: i16,
    ) -> ListOffsetsResponse {
        let mut out = ListOffsetsResponse::default();
        out.topics = r
            .topics
            .into_iter()
            .map(|t| {
                let k = key(&t.name.0);
                let parts = self.logs.partitions(sb, &k).ok();
                let mut tr = ListOffsetsTopicResponse::default();
                tr.partitions = t
                    .partitions
                    .into_iter()
                    .map(|lp| {
                        let mut pr = ListOffsetsPartitionResponse::default();
                        pr.partition_index = lp.partition_index;
                        pr.timestamp = -1;
                        pr.offset = -1;
                        let Some(part) = parts.as_ref().and_then(|ps| {
                            usize::try_from(lp.partition_index)
                                .ok()
                                .and_then(|i| ps.get(i))
                        }) else {
                            pr.error_code = UNKNOWN_TOPIC_OR_PARTITION;
                            return pr;
                        };
                        if version >= 4 {
                            pr.leader_epoch = 0;
                        }
                        match lp.timestamp {
                            -2 => pr.offset = part.start as i64,
                            -1 | -3 => pr.offset = part.next as i64,
                            ts => match self.logs.read(
                                sb,
                                &k,
                                lp.partition_index as u32,
                                part.start,
                                usize::MAX,
                            ) {
                                Ok(b) => {
                                    if let Some((o, t)) = b
                                        .records
                                        .iter()
                                        .map(|r| (r.offset, stamp(&r.meta, r.time)))
                                        .find(|(_, t)| *t >= ts)
                                    {
                                        pr.offset = o as i64;
                                        pr.timestamp = t;
                                    }
                                }
                                Err(e) => pr.error_code = log_code(&e),
                            },
                        }
                        pr
                    })
                    .collect();
                tr.name = t.name;
                tr
            })
            .collect();
        out
    }

    async fn join(&self, sb: &SandboxId, r: JoinGroupRequest, version: i16) -> JoinGroupResponse {
        let mut out = JoinGroupResponse::default();
        let session = Duration::from_millis(r.session_timeout_ms.max(1000) as u64);
        let rebalance = if r.rebalance_timeout_ms > 0 {
            Duration::from_millis(r.rebalance_timeout_ms as u64).min(session)
        } else {
            session
        };
        let req = JoinRequest {
            member_id: r.member_id.to_string(),
            instance: r.group_instance_id.map(|i| i.to_string()),
            protocol_type: r.protocol_type.to_string(),
            protocols: r
                .protocols
                .into_iter()
                .map(|p| (p.name.to_string(), p.metadata.to_vec()))
                .collect(),
            rebalance_timeout: rebalance,
        };
        match self
            .groups
            .join((sb.0.clone(), r.group_id.0.to_string()), req)
            .await
        {
            Ok(j) => {
                out.generation_id = j.generation;
                out.protocol_name = j.protocol.map(|p| s(&p));
                if version >= 7 {
                    out.protocol_type = Some(s(&j.protocol_type));
                }
                out.leader = s(&j.leader);
                out.member_id = s(&j.member_id);
                out.members = j
                    .members
                    .into_iter()
                    .map(|(id, inst, meta)| {
                        let mut m = JoinGroupResponseMember::default();
                        m.member_id = s(&id);
                        m.group_instance_id = inst.map(|i| s(&i));
                        m.metadata = Bytes::from(meta);
                        m
                    })
                    .collect();
            }
            Err(e) => {
                out.error_code = e;
                out.generation_id = -1;
                out.member_id = r.member_id;
            }
        }
        out
    }

    fn commit(&self, sb: &SandboxId, r: OffsetCommitRequest) -> OffsetCommitResponse {
        let group = r.group_id.0.to_string();
        let gate = self.groups.commit_allowed(
            (sb.0.clone(), group.clone()),
            &r.member_id,
            r.generation_id_or_member_epoch,
        );
        let mut out = OffsetCommitResponse::default();
        out.topics = r
            .topics
            .into_iter()
            .map(|t| {
                let k = key(&t.name.0);
                let mut tr = OffsetCommitResponseTopic::default();
                tr.partitions = t
                    .partitions
                    .into_iter()
                    .map(|p| {
                        let mut pr = OffsetCommitResponsePartition::default();
                        pr.partition_index = p.partition_index;
                        pr.error_code = if gate != NONE {
                            gate
                        } else if p.partition_index < 0 || p.committed_offset < 0 {
                            INVALID_REQUEST
                        } else {
                            let meta =
                                json!({"metadata": p.committed_metadata.map(|m| m.to_string())});
                            match self.logs.commit(
                                sb,
                                &k,
                                &group,
                                p.partition_index as u32,
                                p.committed_offset as u64,
                                meta,
                            ) {
                                Ok(()) => NONE,
                                Err(e) => log_code(&e),
                            }
                        };
                        pr
                    })
                    .collect();
                tr.name = t.name;
                tr
            })
            .collect();
        out
    }

    /// Committed offsets for a group: (topic, [(partition, offset, metadata)]).
    fn committed(
        &self,
        sb: &SandboxId,
        group: &str,
        wanted: Option<Vec<(String, Vec<i32>)>>,
    ) -> Vec<(String, Vec<Committed>)> {
        let lookup = |name: &str| {
            self.logs
                .committed(sb, &key(name), group)
                .unwrap_or_default()
        };
        match wanted {
            Some(ts) => ts
                .into_iter()
                .map(|(name, ps)| {
                    let c = lookup(&name);
                    let parts = ps
                        .into_iter()
                        .map(|p| match u32::try_from(p).ok().and_then(|i| c.get(&i)) {
                            Some((o, m)) => (p, *o as i64, meta_str(m)),
                            None => (p, -1, None),
                        })
                        .collect();
                    (name, parts)
                })
                .collect(),
            None => self
                .topics(sb)
                .into_iter()
                .filter_map(|name| {
                    let c = lookup(&name);
                    (!c.is_empty()).then(|| {
                        let parts = c
                            .into_iter()
                            .map(|(p, (o, m))| (p as i32, o as i64, meta_str(&m)))
                            .collect();
                        (name, parts)
                    })
                })
                .collect(),
        }
    }

    fn offset_fetch(
        &self,
        sb: &SandboxId,
        r: OffsetFetchRequest,
        version: i16,
    ) -> OffsetFetchResponse {
        let mut out = OffsetFetchResponse::default();
        if version >= 8 {
            out.groups = r
                .groups
                .into_iter()
                .map(|g| {
                    let wanted = g.topics.map(|ts| {
                        ts.into_iter()
                            .map(|t| (t.name.0.to_string(), t.partition_indexes))
                            .collect()
                    });
                    let mut gr = OffsetFetchResponseGroup::default();
                    gr.topics = self
                        .committed(sb, &g.group_id.0, wanted)
                        .into_iter()
                        .map(|(name, parts)| {
                            let mut t = OffsetFetchResponseTopics::default();
                            t.name = topic(&name);
                            t.partitions = parts
                                .into_iter()
                                .map(|(p, o, m)| {
                                    let mut pr = OffsetFetchResponsePartitions::default();
                                    pr.partition_index = p;
                                    pr.committed_offset = o;
                                    pr.committed_leader_epoch = -1;
                                    pr.metadata = Some(s(m.as_deref().unwrap_or("")));
                                    pr
                                })
                                .collect();
                            t
                        })
                        .collect();
                    gr.group_id = g.group_id;
                    gr
                })
                .collect();
            return out;
        }
        let wanted = r.topics.map(|ts| {
            ts.into_iter()
                .map(|t| (t.name.0.to_string(), t.partition_indexes))
                .collect()
        });
        out.topics = self
            .committed(sb, &r.group_id.0, wanted)
            .into_iter()
            .map(|(name, parts)| {
                let mut t = OffsetFetchResponseTopic::default();
                t.name = topic(&name);
                t.partitions = parts
                    .into_iter()
                    .map(|(p, o, m)| {
                        let mut pr = OffsetFetchResponsePartition::default();
                        pr.partition_index = p;
                        pr.committed_offset = o;
                        pr.committed_leader_epoch = -1;
                        pr.metadata = Some(s(m.as_deref().unwrap_or("")));
                        pr
                    })
                    .collect();
                t
            })
            .collect();
        out
    }
}

/// (partition, offset, metadata)
type Committed = (i32, i64, Option<String>);

fn meta_str(m: &Value) -> Option<String> {
    m.get("metadata")
        .and_then(Value::as_str)
        .map(str::to_string)
}

use kafka_protocol::messages::api_versions_response::ApiVersion;
use kafka_protocol::messages::create_topics_response::CreatableTopicResult;
use kafka_protocol::messages::delete_topics_response::DeletableTopicResult;
use kafka_protocol::messages::fetch_response::{FetchableTopicResponse, PartitionData};
use kafka_protocol::messages::find_coordinator_response::Coordinator as Coordinator_;
use kafka_protocol::messages::join_group_response::JoinGroupResponseMember;
use kafka_protocol::messages::leave_group_response::MemberResponse;
use kafka_protocol::messages::list_groups_response::ListedGroup;
use kafka_protocol::messages::list_offsets_response::{
    ListOffsetsPartitionResponse, ListOffsetsTopicResponse,
};
use kafka_protocol::messages::metadata_response::{
    MetadataResponseBroker, MetadataResponsePartition, MetadataResponseTopic,
};
use kafka_protocol::messages::offset_commit_response::{
    OffsetCommitResponsePartition, OffsetCommitResponseTopic,
};
use kafka_protocol::messages::offset_fetch_response::{
    OffsetFetchResponseGroup, OffsetFetchResponsePartition, OffsetFetchResponsePartitions,
    OffsetFetchResponseTopic, OffsetFetchResponseTopics,
};
use kafka_protocol::messages::produce_response::{PartitionProduceResponse, TopicProduceResponse};
use mcle_sdk::inspect::{Container, ContainerKind, InspectedMessage, Inspector};
