#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use bytes::{Bytes, BytesMut};
use kafka_protocol::messages::*;
use kafka_protocol::protocol::{Decodable, Encodable, StrBytes};
use kafka_protocol::records::{
    Compression, Record, RecordBatchDecoder, RecordBatchEncoder, RecordEncodeOptions, TimestampType,
};
use mcle_sdk::WireServer;
use mcle_wire_kafka::KafkaServer;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

struct Client {
    s: TcpStream,
    corr: i32,
}

impl Client {
    async fn call(&mut self, req: RequestKind, k: ApiKey, version: i16) -> ResponseKind {
        self.corr += 1;
        let mut h = RequestHeader::default();
        h.request_api_key = k as i16;
        h.request_api_version = version;
        h.correlation_id = self.corr;
        let mut buf = BytesMut::new();
        h.encode(&mut buf, k.request_header_version(version))
            .unwrap();
        req.encode(&mut buf, version).unwrap();
        self.s.write_i32(buf.len() as i32).await.unwrap();
        self.s.write_all(&buf).await.unwrap();
        let len = self.s.read_i32().await.unwrap();
        let mut out = vec![0u8; len as usize];
        self.s.read_exact(&mut out).await.unwrap();
        let mut b = Bytes::from(out);
        let rh = ResponseHeader::decode(&mut b, k.response_header_version(version)).unwrap();
        assert_eq!(rh.correlation_id, self.corr);
        ResponseKind::decode(k, &mut b, version).unwrap()
    }
}

async fn start() -> Client {
    let host = mcle_core::build_host(&mcle_core::CoreOptions::default()).unwrap();
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let server = KafkaServer::new(&host);
    assert_eq!((server.name(), server.default_port()), ("kafka", 9092));
    tokio::spawn(async move { server.serve(l).await });
    Client {
        s: TcpStream::connect(addr).await.unwrap(),
        corr: 0,
    }
}

fn record(offset: i64, value: &str) -> Record {
    Record {
        transactional: false,
        control: false,
        delete_horizon: false,
        partition_leader_epoch: 0,
        producer_id: -1,
        producer_epoch: -1,
        timestamp_type: TimestampType::Creation,
        offset,
        sequence: -1,
        timestamp: 1_700_000_000_000 + offset,
        key: Some(Bytes::from_static(b"k")),
        value: Some(Bytes::from(value.to_string())),
        headers: Default::default(),
    }
}

#[tokio::test]
async fn api_versions_metadata_produce_fetch() {
    let mut c = start().await;
    let ResponseKind::ApiVersions(v) = c
        .call(
            RequestKind::ApiVersions(Default::default()),
            ApiKey::ApiVersions,
            3,
        )
        .await
    else {
        panic!()
    };
    assert_eq!(v.error_code, 0);
    assert!(v.api_keys.iter().any(|a| a.api_key == ApiKey::Fetch as i16));

    let mut t = create_topics_request::CreatableTopic::default();
    t.name = TopicName(StrBytes::from_static_str("t"));
    t.num_partitions = 2;
    t.replication_factor = 1;
    let mut ct = CreateTopicsRequest::default();
    ct.topics = vec![t];
    let ResponseKind::CreateTopics(r) = c
        .call(
            RequestKind::CreateTopics(ct.clone()),
            ApiKey::CreateTopics,
            5,
        )
        .await
    else {
        panic!()
    };
    assert_eq!((r.topics[0].error_code, r.topics[0].num_partitions), (0, 2));
    let ResponseKind::CreateTopics(r) = c
        .call(RequestKind::CreateTopics(ct), ApiKey::CreateTopics, 5)
        .await
    else {
        panic!()
    };
    assert_eq!(r.topics[0].error_code, 36);

    let mut records = BytesMut::new();
    RecordBatchEncoder::encode(
        &mut records,
        &[record(0, "a"), record(1, "b")],
        &RecordEncodeOptions {
            version: 2,
            compression: Compression::None,
        },
    )
    .unwrap();
    let mut pd = produce_request::PartitionProduceData::default();
    pd.index = 1;
    pd.records = Some(records.freeze());
    let mut td = produce_request::TopicProduceData::default();
    td.name = TopicName(StrBytes::from_static_str("t"));
    td.partition_data = vec![pd];
    let mut pr = ProduceRequest::default();
    pr.acks = -1;
    pr.topic_data = vec![td];
    let ResponseKind::Produce(r) = c.call(RequestKind::Produce(pr), ApiKey::Produce, 9).await
    else {
        panic!()
    };
    let p = &r.responses[0].partition_responses[0];
    assert_eq!((p.error_code, p.base_offset), (0, 0));

    let mut fp = fetch_request::FetchPartition::default();
    fp.partition = 1;
    fp.fetch_offset = 1;
    fp.partition_max_bytes = 1 << 20;
    let mut ft = fetch_request::FetchTopic::default();
    ft.topic = TopicName(StrBytes::from_static_str("t"));
    ft.partitions = vec![fp];
    let mut fr = FetchRequest::default();
    fr.max_bytes = 1 << 20;
    fr.topics = vec![ft];
    let ResponseKind::Fetch(r) = c.call(RequestKind::Fetch(fr), ApiKey::Fetch, 11).await else {
        panic!()
    };
    let pd = &r.responses[0].partitions[0];
    assert_eq!((pd.error_code, pd.high_watermark), (0, 2));
    let mut b = pd.records.clone().unwrap();
    let set = RecordBatchDecoder::decode(&mut b).unwrap();
    assert_eq!(set.records.len(), 1);
    assert_eq!(set.records[0].offset, 1);
    assert_eq!(set.records[0].value.as_deref(), Some(&b"b"[..]));
    assert_eq!(set.records[0].timestamp, 1_700_000_000_001);

    let mut lp = list_offsets_request::ListOffsetsPartition::default();
    lp.partition_index = 1;
    lp.timestamp = 1_700_000_000_001;
    let mut lt = list_offsets_request::ListOffsetsTopic::default();
    lt.name = TopicName(StrBytes::from_static_str("t"));
    lt.partitions = vec![lp];
    let mut lr = ListOffsetsRequest::default();
    lr.topics = vec![lt];
    let ResponseKind::ListOffsets(r) = c
        .call(RequestKind::ListOffsets(lr), ApiKey::ListOffsets, 7)
        .await
    else {
        panic!()
    };
    assert_eq!(r.topics[0].partitions[0].offset, 1);

    let mut mt = metadata_request::MetadataRequestTopic::default();
    mt.name = Some(TopicName(StrBytes::from_static_str("missing")));
    let mut mr = MetadataRequest::default();
    mr.topics = Some(vec![mt]);
    mr.allow_auto_topic_creation = false;
    let ResponseKind::Metadata(r) = c
        .call(RequestKind::Metadata(mr), ApiKey::Metadata, 12)
        .await
    else {
        panic!()
    };
    assert_eq!(r.topics[0].error_code, 3);
    assert_eq!(
        r.brokers[0].port,
        i32::from(c.s.peer_addr().unwrap().port())
    );
}

#[tokio::test]
async fn metadata_authorized_operations() {
    let mut c = start().await;
    let mut t = metadata_request::MetadataRequestTopic::default();
    t.name = Some(TopicName(StrBytes::from_static_str("ops")));
    let mut r = MetadataRequest::default();
    r.topics = Some(vec![t]);
    r.allow_auto_topic_creation = true;
    let ResponseKind::Metadata(m) = c
        .call(RequestKind::Metadata(r.clone()), ApiKey::Metadata, 8)
        .await
    else {
        panic!()
    };
    assert_eq!(m.cluster_authorized_operations, i32::MIN);
    assert_eq!(m.topics[0].topic_authorized_operations, i32::MIN);

    r.include_cluster_authorized_operations = true;
    r.include_topic_authorized_operations = true;
    let ResponseKind::Metadata(m) = c.call(RequestKind::Metadata(r), ApiKey::Metadata, 8).await
    else {
        panic!()
    };
    let bits = |v: i32| (0..32).filter(|b| v >> b & 1 == 1).collect::<Vec<_>>();
    assert_eq!(
        bits(m.cluster_authorized_operations),
        [5, 7, 8, 9, 10, 11, 12]
    );
    assert_eq!(
        bits(m.topics[0].topic_authorized_operations),
        [3, 4, 5, 6, 7, 8, 10, 11]
    );
}
