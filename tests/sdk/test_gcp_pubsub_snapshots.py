# verifies(L2): gcp/pubsub: projects.snapshots.create, projects.snapshots.get, projects.snapshots.list, projects.snapshots.patch, projects.snapshots.delete
# verifies(L2): gcp/pubsub: projects.snapshots.getIamPolicy, projects.snapshots.setIamPolicy, projects.snapshots.testIamPermissions
# verifies(L2): gcp/pubsub: projects.subscriptions.seek, projects.subscriptions.detach, projects.topics.snapshots.list, projects.topics.subscriptions.list
# verifies(L2): gcp/pubsub: projects.schemas.create, projects.schemas.get, projects.schemas.list, projects.schemas.delete, projects.schemas.commit, projects.schemas.rollback
# verifies(L2): gcp/pubsub: projects.schemas.listRevisions, projects.schemas.deleteRevision, projects.schemas.validate, projects.schemas.validateMessage
# verifies(L2): gcp/pubsub: projects.schemas.getIamPolicy, projects.schemas.setIamPolicy, projects.schemas.testIamPermissions
import base64
import datetime
import json
import uuid

import pytest
import requests
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.iam.v1 import policy_pb2
from google.protobuf import field_mask_pb2
from google.pubsub_v1.services.publisher import PublisherClient
from google.pubsub_v1.services.schema_service import SchemaServiceClient
from google.pubsub_v1.services.subscriber import SubscriberClient
from google.pubsub_v1.types import Encoding, Schema

from conftest import start

P = "projects/snap-" + uuid.uuid4().hex[:6]
AVRO = json.dumps({"type": "record", "name": "Order", "fields": [{"name": "id", "type": "string"}]})
AVRO2 = json.dumps(
    {"type": "record", "name": "Order", "fields": [{"name": "id", "type": "string"}, {"name": "n", "type": "int", "default": 0}]}
)
PROTO = 'syntax = "proto3"; message Order { string id = 1; int32 n = 2; }'


@pytest.fixture(params=["rest", "grpc"])
def clients(request, mcle, monkeypatch):
    monkeypatch.setitem(globals(), "P", "projects/snap-" + uuid.uuid4().hex[:8])
    if request.param == "grpc":
        monkeypatch.setenv("PUBSUB_EMULATOR_HOST", mcle.split("://")[1])
        import grpc

        from google.pubsub_v1.services.publisher.transports.grpc import PublisherGrpcTransport
        from google.pubsub_v1.services.schema_service.transports.grpc import SchemaServiceGrpcTransport
        from google.pubsub_v1.services.subscriber.transports.grpc import SubscriberGrpcTransport

        channel = grpc.insecure_channel(mcle.split("://")[1])
        return (
            PublisherClient(transport=PublisherGrpcTransport(channel=channel)),
            SubscriberClient(transport=SubscriberGrpcTransport(channel=channel)),
            SchemaServiceClient(transport=SchemaServiceGrpcTransport(channel=channel)),
        )
    kw = dict(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))
    return PublisherClient(**kw), SubscriberClient(**kw), SchemaServiceClient(**kw)


def pull(sub, name):
    got = sub.pull(subscription=name, max_messages=20, return_immediately=True).received_messages
    if got:
        sub.acknowledge(subscription=name, ack_ids=[m.ack_id for m in got])
    return sorted(m.message.data.decode() for m in got)


def test_snapshot_and_seek(clients):
    pub, sub, _ = clients
    topic, s = P + "/topics/t", P + "/subscriptions/s"
    pub.create_topic(name=topic)
    sub.create_subscription(name=s, topic=topic)
    pub.publish(topic=topic, messages=[{"data": b"a"}, {"data": b"b"}])
    snap = P + "/snapshots/one"
    made = sub.create_snapshot(name=snap, subscription=s)
    assert made.topic == topic and made.expire_time > datetime.datetime.now(datetime.timezone.utc)
    with pytest.raises((ex.Conflict, ex.AlreadyExists)):
        sub.create_snapshot(name=snap, subscription=s)
    pub.publish(topic=topic, messages=[{"data": b"c"}])
    assert pull(sub, s) == ["a", "b", "c"]
    sub.seek(request={"subscription": s, "snapshot": snap})
    assert pull(sub, s) == ["a", "b", "c"]

    assert sub.get_snapshot(snapshot=snap).name == snap
    assert [x.name for x in sub.list_snapshots(project=P)] == [snap]
    assert list(pub.list_topic_snapshots(topic=topic)) == [snap]
    assert list(pub.list_topic_subscriptions(topic=topic)) == [s]
    updated = sub.update_snapshot(
        snapshot={"name": snap, "labels": {"k": "v"}}, update_mask=field_mask_pb2.FieldMask(paths=["labels"])
    )
    assert dict(updated.labels) == {"k": "v"}
    sub.set_iam_policy(
        request={"resource": snap, "policy": policy_pb2.Policy(bindings=[policy_pb2.Binding(role="roles/viewer", members=["allUsers"])])}
    )
    assert sub.get_iam_policy(request={"resource": snap}).bindings[0].role == "roles/viewer"
    assert sub.test_iam_permissions(request={"resource": snap, "permissions": ["pubsub.snapshots.get"]}).permissions
    sub.delete_snapshot(snapshot=snap)
    with pytest.raises(ex.NotFound):
        sub.get_snapshot(snapshot=snap)

    pub.detach_subscription(request={"subscription": s})
    with pytest.raises(ex.FailedPrecondition):
        sub.pull(subscription=s, max_messages=1, return_immediately=True)
    assert list(pub.list_topic_subscriptions(topic=topic)) == []


def test_seek_to_time(clients):
    pub, sub, _ = clients
    topic, s = P + "/topics/tt", P + "/subscriptions/st"
    pub.create_topic(name=topic)
    sub.create_subscription(request={"name": s, "topic": topic, "retain_acked_messages": True})
    before = datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(seconds=30)
    pub.publish(topic=topic, messages=[{"data": b"a"}])
    assert pull(sub, s) == ["a"]
    assert pull(sub, s) == []
    sub.seek(request={"subscription": s, "time": before})
    assert pull(sub, s) == ["a"]
    pub.publish(topic=topic, messages=[{"data": b"b"}])
    sub.seek(request={"subscription": s, "time": datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(seconds=30)})
    assert pull(sub, s) == []


@pytest.mark.parametrize("kind,definition,bad", [(Schema.Type.AVRO, AVRO, b'{"id": 1}'), (Schema.Type.PROTOCOL_BUFFER, PROTO, b'{"nope": 1}')])
def test_schema_validation_on_publish(clients, kind, definition, bad):
    pub, sub, schemas = clients
    made = schemas.create_schema(parent=P, schema={"type_": kind, "definition": definition}, schema_id="ord")
    assert made.name == P + "/schemas/ord" and made.revision_id
    topic, s = P + "/topics/sch", P + "/subscriptions/sch"
    pub.create_topic(request={"name": topic, "schema_settings": {"schema": made.name, "encoding": Encoding.JSON}})
    sub.create_subscription(name=s, topic=topic)
    pub.publish(topic=topic, messages=[{"data": b'{"id": "x"}'}])
    with pytest.raises(ex.InvalidArgument):
        pub.publish(topic=topic, messages=[{"data": bad}])
    got = sub.pull(subscription=s, max_messages=5, return_immediately=True).received_messages
    assert [m.message.attributes["googclient_schemarevisionid"] for m in got] == [made.revision_id]
    schemas.validate_message(request={"parent": P, "name": made.name, "message": b'{"id":"y"}', "encoding": Encoding.JSON})
    schemas.validate_message(request={"parent": P, "schema": {"type_": kind, "definition": definition}, "message": b'{"id":"y"}', "encoding": Encoding.JSON})
    with pytest.raises(ex.InvalidArgument):
        schemas.validate_message(request={"parent": P, "name": made.name, "message": bad, "encoding": Encoding.JSON})


def test_schema_revisions(clients):
    _, _, schemas = clients
    name = P + "/schemas/rev"
    first = schemas.create_schema(parent=P, schema={"type_": Schema.Type.AVRO, "definition": AVRO}, schema_id="rev")
    second = schemas.commit_schema(name=name, schema={"name": name, "type_": Schema.Type.AVRO, "definition": AVRO2})
    assert second.revision_id != first.revision_id
    assert schemas.get_schema(name=name).definition == AVRO2
    assert schemas.get_schema(name=f"{name}@{first.revision_id}").definition == AVRO
    back = schemas.rollback_schema(name=name, revision_id=first.revision_id)
    assert back.definition == AVRO and len(list(schemas.list_schema_revisions(name=name))) == 3
    schemas.delete_schema_revision(request={"name": f"{name}@{second.revision_id}"})
    assert len(list(schemas.list_schema_revisions(name=name))) == 2
    assert [x.name for x in schemas.list_schemas(parent=P)] == [name]
    schemas.validate_schema(parent=P, schema={"type_": Schema.Type.AVRO, "definition": AVRO})
    with pytest.raises(ex.InvalidArgument):
        schemas.validate_schema(parent=P, schema={"type_": Schema.Type.PROTOCOL_BUFFER, "definition": "message {"})
    schemas.set_iam_policy(
        request={"resource": name, "policy": policy_pb2.Policy(bindings=[policy_pb2.Binding(role="roles/viewer", members=["allUsers"])])}
    )
    assert schemas.get_iam_policy(request={"resource": name}).bindings
    assert schemas.test_iam_permissions(request={"resource": name, "permissions": ["pubsub.schemas.get"]}).permissions
    schemas.delete_schema(name=name)
    with pytest.raises(ex.NotFound):
        schemas.get_schema(name=name)


@pytest.fixture
def enforced():
    yield from start({"MCLE_IAM": "enforce"})


def test_permissions_enforced(enforced):
    project = "p" + uuid.uuid4().hex[:8]
    email = f"admin@{project}.iam.gserviceaccount.com"
    part = lambda v: base64.urlsafe_b64encode(json.dumps(v).encode()).decode().rstrip("=")
    admin = {"authorization": f"Bearer {part({'alg': 'RS256'})}.{part({'email': email})}.c2ln"}
    policy = {"policy": {"bindings": [{"role": "roles/owner", "members": [f"serviceAccount:{email}"]}]}}
    requests.post(f"{enforced}/v1/projects/{project}:setIamPolicy", timeout=30, json=policy).raise_for_status()
    stranger = {"authorization": f"Bearer {part({'alg': 'RS256'})}.{part({'email': 'x@y.iam.gserviceaccount.com'})}.c2ln"}
    base = f"{enforced}/v1/projects/{project}"
    body = {"type": "AVRO", "definition": AVRO}
    assert requests.post(f"{base}/schemas?schemaId=abc", json=body, headers=admin, timeout=30).status_code == 200
    assert requests.get(f"{base}/schemas/abc", headers=stranger, timeout=30).status_code == 403
    assert requests.get(f"{base}/snapshots", headers=admin, timeout=30).status_code == 200
    assert requests.get(f"{base}/snapshots", headers=stranger, timeout=30).status_code == 403
