#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;
use bytes::{Bytes as Buf, BytesMut};
use kafka_protocol::messages::alter_configs_request::{AlterConfigsResource, AlterableConfig};
use kafka_protocol::messages::create_partitions_request::{
    CreatePartitionsAssignment, CreatePartitionsTopic,
};
use kafka_protocol::messages::create_topics_request::{
    CreatableReplicaAssignment, CreatableTopic, CreatableTopicConfig,
};
use kafka_protocol::messages::delete_topics_request::DeleteTopicState;
use kafka_protocol::messages::describe_configs_request::DescribeConfigsResource;
use kafka_protocol::messages::fetch_request::{FetchPartition, FetchTopic, ForgottenTopic};
use kafka_protocol::messages::incremental_alter_configs_request::{
    AlterConfigsResource as IncrementalResource, AlterableConfig as IncrementalConfig,
};
use kafka_protocol::messages::join_group_request::JoinGroupRequestProtocol;
use kafka_protocol::messages::leave_group_request::MemberIdentity;
use kafka_protocol::messages::list_offsets_request::{ListOffsetsPartition, ListOffsetsTopic};
use kafka_protocol::messages::metadata_request::MetadataRequestTopic;
use kafka_protocol::messages::offset_commit_request::{
    OffsetCommitRequestPartition, OffsetCommitRequestTopic,
};
use kafka_protocol::messages::offset_fetch_request::{
    OffsetFetchRequestGroup, OffsetFetchRequestTopic, OffsetFetchRequestTopics,
};
use kafka_protocol::messages::produce_request::{PartitionProduceData, TopicProduceData};
use kafka_protocol::messages::sync_group_request::SyncGroupRequestAssignment;
use kafka_protocol::messages::*;
use kafka_protocol::protocol::{Encodable, StrBytes};
use mcle_sdk::WireServer;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn s(v: &'static str) -> StrBytes {
    StrBytes::from_static_str(v)
}

fn t() -> TopicName {
    TopicName(s("t"))
}

fn data() -> Buf {
    Buf::from_static(b"abc")
}

macro_rules! with {
    ($ty:ty; $($field:ident: $value:expr),* $(,)?) => {{
        let mut m = <$ty>::default();
        $(m.$field = $value;)*
        m
    }};
}

/// A request of each kind with every array the version has filled in.
fn sample(k: ApiKey, v: i16) -> RequestKind {
    match k {
        ApiKey::Produce => RequestKind::Produce(with! { ProduceRequest;
            topic_data: vec![with! { TopicProduceData;
                name: t(),
                partition_data: vec![with! { PartitionProduceData; records: Some(data()) }],
            }],
        }),
        ApiKey::Fetch => {
            let mut r = FetchRequest::default();
            r.topics = vec![with! { FetchTopic;
                topic: t(),
                partitions: vec![FetchPartition::default()],
            }];
            if v >= 7 {
                r.forgotten_topics_data =
                    vec![with! { ForgottenTopic; topic: t(), partitions: vec![0] }];
            }
            if v >= 11 {
                r.rack_id = s("r");
            }
            if v >= 12 {
                r.cluster_id = Some(s("c"));
            }
            RequestKind::Fetch(r)
        }
        ApiKey::DescribeConfigs => RequestKind::DescribeConfigs(with! { DescribeConfigsRequest;
            resources: vec![with! { DescribeConfigsResource;
                resource_name: s("t"),
                configuration_keys: Some(vec![s("retention.ms")]),
            }],
        }),
        ApiKey::AlterConfigs => RequestKind::AlterConfigs(with! { AlterConfigsRequest;
            resources: vec![with! { AlterConfigsResource;
                resource_name: s("t"),
                configs: vec![with! { AlterableConfig; name: s("retention.ms"), value: Some(s("1")) }],
            }],
        }),
        ApiKey::IncrementalAlterConfigs => {
            RequestKind::IncrementalAlterConfigs(with! { IncrementalAlterConfigsRequest;
                resources: vec![with! { IncrementalResource;
                    resource_name: s("t"),
                    configs: vec![with! { IncrementalConfig; name: s("retention.ms"), value: Some(s("1")) }],
                }],
            })
        }
        ApiKey::CreatePartitions => RequestKind::CreatePartitions(with! { CreatePartitionsRequest;
            topics: vec![with! { CreatePartitionsTopic;
                name: t(),
                assignments: Some(vec![with! { CreatePartitionsAssignment; broker_ids: vec![BrokerId(0)] }]),
            }],
        }),
        ApiKey::ListOffsets => RequestKind::ListOffsets(with! { ListOffsetsRequest;
            topics: vec![with! { ListOffsetsTopic;
                name: t(),
                partitions: vec![ListOffsetsPartition::default()],
            }],
        }),
        ApiKey::Metadata => RequestKind::Metadata(with! { MetadataRequest;
            topics: Some(vec![with! { MetadataRequestTopic; name: Some(t()) }]),
        }),
        ApiKey::OffsetCommit => RequestKind::OffsetCommit(with! { OffsetCommitRequest;
            group_id: GroupId(s("g")),
            topics: vec![with! { OffsetCommitRequestTopic;
                name: t(),
                partitions: vec![
                    with! { OffsetCommitRequestPartition; committed_metadata: Some(s("m")) }
                ],
            }],
        }),
        ApiKey::OffsetFetch if v <= 7 => RequestKind::OffsetFetch(with! { OffsetFetchRequest;
            group_id: GroupId(s("g")),
            topics: Some(vec![
                with! { OffsetFetchRequestTopic; name: t(), partition_indexes: vec![0] }
            ]),
        }),
        ApiKey::OffsetFetch => RequestKind::OffsetFetch(with! { OffsetFetchRequest;
            groups: vec![with! { OffsetFetchRequestGroup;
                group_id: GroupId(s("g")),
                topics: Some(vec![
                    with! { OffsetFetchRequestTopics; name: t(), partition_indexes: vec![0] }
                ]),
            }],
        }),
        ApiKey::FindCoordinator if v <= 3 => {
            RequestKind::FindCoordinator(with! { FindCoordinatorRequest; key: s("g") })
        }
        ApiKey::FindCoordinator => RequestKind::FindCoordinator(
            with! { FindCoordinatorRequest; coordinator_keys: vec![s("g")] },
        ),
        ApiKey::JoinGroup => RequestKind::JoinGroup(with! { JoinGroupRequest;
            group_id: GroupId(s("g")),
            session_timeout_ms: 1000,
            protocol_type: s("consumer"),
            protocols: vec![
                with! { JoinGroupRequestProtocol; name: s("range"), metadata: data() }
            ],
        }),
        ApiKey::Heartbeat => {
            RequestKind::Heartbeat(with! { HeartbeatRequest; group_id: GroupId(s("g")) })
        }
        ApiKey::LeaveGroup if v <= 2 => RequestKind::LeaveGroup(
            with! { LeaveGroupRequest; group_id: GroupId(s("g")), member_id: s("m") },
        ),
        ApiKey::LeaveGroup => RequestKind::LeaveGroup(with! { LeaveGroupRequest;
            group_id: GroupId(s("g")),
            members: vec![with! { MemberIdentity; member_id: s("m") }],
        }),
        ApiKey::SyncGroup => RequestKind::SyncGroup(with! { SyncGroupRequest;
            group_id: GroupId(s("g")),
            assignments: vec![
                with! { SyncGroupRequestAssignment; member_id: s("m"), assignment: data() }
            ],
        }),
        ApiKey::ListGroups if v >= 4 => {
            RequestKind::ListGroups(with! { ListGroupsRequest; states_filter: vec![s("Stable")] })
        }
        ApiKey::ListGroups => RequestKind::ListGroups(Default::default()),
        ApiKey::SaslHandshake => {
            RequestKind::SaslHandshake(with! { SaslHandshakeRequest; mechanism: s("PLAIN") })
        }
        ApiKey::ApiVersions => RequestKind::ApiVersions(Default::default()),
        ApiKey::CreateTopics => RequestKind::CreateTopics(with! { CreateTopicsRequest;
            topics: vec![with! { CreatableTopic;
                name: t(),
                assignments: vec![
                    with! { CreatableReplicaAssignment; broker_ids: vec![BrokerId(0)] }
                ],
                configs: vec![
                    with! { CreatableTopicConfig; name: s("retention.ms"), value: Some(s("1")) }
                ],
            }],
        }),
        ApiKey::DeleteTopics if v <= 5 => {
            RequestKind::DeleteTopics(with! { DeleteTopicsRequest; topic_names: vec![t()] })
        }
        ApiKey::DeleteTopics => RequestKind::DeleteTopics(with! { DeleteTopicsRequest;
            topics: vec![with! { DeleteTopicState; name: Some(t()) }],
        }),
        ApiKey::InitProducerId => RequestKind::InitProducerId(Default::default()),
        ApiKey::SaslAuthenticate => {
            RequestKind::SaslAuthenticate(with! { SaslAuthenticateRequest; auth_bytes: data() })
        }
        k => panic!("no sample for {k:?}"),
    }
}

fn frame(k: ApiKey, v: i16) -> Vec<u8> {
    let mut h = RequestHeader::default();
    h.request_api_key = k as i16;
    h.request_api_version = v;
    h.client_id = Some(s("c"));
    let mut buf = BytesMut::new();
    h.encode(&mut buf, k.request_header_version(v)).unwrap();
    sample(k, v)
        .encode(&mut buf, v)
        .unwrap_or_else(|e| panic!("{k:?} v{v}: {e}"));
    buf.to_vec()
}

fn accepted() -> impl Iterator<Item = (ApiKey, i16)> {
    ApiKey::iter()
        .filter_map(|k| crate::supported(k).map(|r| (k, r)))
        .flat_map(|(k, (min, max))| (min..=max).map(move |v| (k, v)))
}

/// `frame` with the length at `at` claiming 2^31-1 (or the most its width holds).
fn inflate(frame: &[u8], at: usize, width: usize) -> Vec<u8> {
    let mut out = frame[..at].to_vec();
    let mut skip = width;
    match width {
        0 => {
            // A compact length is stored plus one; a tag count or size is stored as it is.
            out.extend([0x80, 0x80, 0x80, 0x80, 0x08]);
            skip = 1 + frame[at..].iter().take_while(|b| **b >= 0x80).count();
        }
        2 => out.extend(i16::MAX.to_be_bytes()),
        _ => out.extend(i32::MAX.to_be_bytes()),
    }
    out.extend(&frame[at + skip..]);
    out
}

#[test]
fn every_accepted_request_passes_and_is_read_to_the_end() {
    let mut n = 0;
    for (k, v) in accepted() {
        let f = frame(k, v);
        let mut w = Walker::new(&f);
        w.request(k, v).unwrap_or_else(|_| panic!("{k:?} v{v}"));
        assert_eq!(w.left(), 0, "{k:?} v{v}");
        n += 1;
    }
    assert!(n > 90, "{n}");
}

/// Peak virtual memory in bytes, which an oversized reservation raises even if never touched.
fn peak() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("VmPeak:"))?;
    Some(line.split_whitespace().nth(1)?.parse::<u64>().ok()? * 1024)
}

async fn send(addr: std::net::SocketAddr, body: &[u8]) -> Vec<u8> {
    let mut c = TcpStream::connect(addr).await.unwrap();
    c.write_i32(body.len() as i32).await.unwrap();
    c.write_all(body).await.unwrap();
    c.shutdown().await.unwrap();
    let mut out = Vec::new();
    let _ = c.read_to_end(&mut out).await;
    out
}

#[tokio::test]
async fn oversized_lengths_are_refused_and_the_server_lives() {
    let host = mcle_core::build_host(&mcle_core::CoreOptions::default()).unwrap();
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let server = crate::KafkaServer::new(&host);
    tokio::spawn(async move { server.serve(l).await });
    let probe = frame(ApiKey::Metadata, 1);
    assert!(!send(addr, &probe).await.is_empty());
    let before = peak();

    let mut tried = 0;
    for (k, v) in accepted() {
        let f = frame(k, v);
        let mut w = Walker::new(&f);
        w.request(k, v).unwrap();
        for (at, width) in w.lengths {
            let bad = inflate(&f, at, width);
            // A tag's size is ignored for Fetch's cluster id, as the decoder ignores it.
            if request(k, v, &bad).is_ok() {
                assert_eq!((k, width), (ApiKey::Fetch, 0), "v{v} at {at}");
                continue;
            }
            assert!(send(addr, &bad).await.is_empty(), "{k:?} v{v} at {at}");
            tried += 1;
        }
    }
    assert!(tried > 400, "{tried}");

    // A frame length with nothing behind it.
    let mut c = TcpStream::connect(addr).await.unwrap();
    c.write_i32(crate::MAX_FRAME).await.unwrap();
    c.shutdown().await.unwrap();
    let _ = c.read_to_end(&mut Vec::new()).await;

    assert!(!send(addr, &probe).await.is_empty());
    if let (Some(a), Some(b)) = (before, peak()) {
        assert!(b - a < 1 << 30, "grew by {} bytes", b - a);
    }
}

#[test]
fn more_elements_than_the_limit_are_refused() {
    let mut r = MetadataRequest::default();
    r.topics = Some(vec![MetadataRequestTopic::default(); MAX_ELEMENTS + 1]);
    let mut buf = BytesMut::new();
    RequestHeader::default().encode(&mut buf, 1).unwrap();
    r.encode(&mut buf, 1).unwrap();
    assert!(request(ApiKey::Metadata, 1, &buf).is_err());
}

fn batch(attributes: i16, count: i32, records: &[u8]) -> Vec<u8> {
    let mut b = vec![0u8; 8];
    b.extend((49 + records.len() as i32).to_be_bytes());
    b.extend([0, 0, 0, 0, 2, 0, 0, 0, 0]);
    b.extend(attributes.to_be_bytes());
    b.extend([0u8; 34]);
    b.extend(count.to_be_bytes());
    b.extend(records);
    b
}

#[test]
fn record_batches_must_hold_what_they_claim() {
    // size 6, attributes, deltas, no key, no value, no headers
    let record = [12, 0, 0, 0, 1, 1, 0];
    assert_eq!(batches(&batch(0, 1, &record)), Ok(()));
    let huge = [254, 255, 255, 255, 15];
    let many_headers = [&[20, 0, 0, 0, 1, 1][..], &huge].concat();
    for bad in [
        batch(0, i32::MAX, &record),
        batch(0, 2, &record),
        batch(0, -1, &record),
        batch(0, 1, &huge),
        batch(0, 1, &many_headers),
        batch(0, 1, &[10, 0, 0, 0, 254, 255, 255, 255, 15]),
    ] {
        assert_eq!(batches(&bad), Err(BadBatch::Corrupt), "{bad:?}");
    }
    for codec in 1..=4 {
        assert_eq!(
            batches(&batch(codec, 1, &record)),
            Err(BadBatch::Compressed)
        );
    }
    let mut long = batch(0, 1, &record);
    long[8..12].copy_from_slice(&i32::MAX.to_be_bytes());
    assert_eq!(batches(&long), Err(BadBatch::Corrupt));
}
