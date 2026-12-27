# Cloud Storage over gRPC (`google.storage.v2`) with the client library's generated gRPC client.
# verifies(L2): gcp/storage: buckets.insert, buckets.get, buckets.list, buckets.patch, buckets.delete, buckets.getIamPolicy, buckets.setIamPolicy, buckets.testIamPermissions
# verifies(L2): gcp/storage: objects.insert.media, objects.insert.resumable, objects.get, objects.download, objects.list, objects.patch, objects.delete, objects.compose, objects.rewrite
import asyncio
import base64
import hashlib
import importlib
import subprocess
import sys
import threading
import time

import google_crc32c
import grpc
import pytest
import requests
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import _storage_v2 as s2
from google.cloud import iam_v2, storage
from google.cloud._storage_v2.services.storage.transports import StorageGrpcTransport
from google.iam.v1 import policy_pb2
from google.protobuf import field_mask_pb2
from google.type import expr_pb2
from google.pubsub_v1.services.publisher import PublisherClient
from google.pubsub_v1.services.subscriber import SubscriberClient

from conftest import _binary, start

P = "mcle-proj"
MIB = 1024 * 1024


def hostport(url):
    return url.split("://")[1]


def gcs(url):
    """The JSON API client, on the same emulator."""
    return storage.Client(project=P, credentials=AnonymousCredentials(), client_options={"api_endpoint": url})


def client(url):
    channel = grpc.insecure_channel(hostport(url))
    return s2.StorageClient(transport=StorageGrpcTransport(channel=channel))


def path(bucket):
    return f"projects/_/buckets/{bucket}"


def make_bucket(c, name, **bucket):
    return c.create_bucket(parent="projects/_", bucket_id=name,
                           bucket={"project": f"projects/{P}", **bucket})


def crc(data):
    return google_crc32c.value(data)


def data_of(data):
    return {"content": data, "crc32c": crc(data)}


def pattern(size):
    return (hashlib.sha256(b"seed").digest() * (size // 32 + 1))[:size]


def spec(bucket, name, **more):
    return s2.WriteObjectSpec(resource={"bucket": path(bucket), "name": name}, **more)


def write(c, bucket, name, data, piece=2 * MIB, checksums=True, **more):
    def requests_():
        for at in range(0, max(len(data), 1), piece):
            chunk = data[at:at + piece]
            last = at + piece >= len(data)
            r = s2.WriteObjectRequest(write_offset=at, checksummed_data=data_of(chunk), finish_write=last)
            if at == 0:
                r.write_object_spec = spec(bucket, name, **more)
            if last and checksums:
                r.object_checksums = {"crc32c": crc(data), "md5_hash": hashlib.md5(data).digest()}
            yield r

    return c.write_object(requests=requests_()).resource


def read(c, bucket, name, **request):
    responses = list(c.read_object(request={"bucket": path(bucket), "object_": name, **request}))
    data = b""
    for r in responses:
        piece = r.checksummed_data.content
        assert len(piece) <= 2 * MIB and r.checksummed_data.crc32c == crc(piece)
        data += piece
    return data, responses[0]


def test_buckets_are_shared_with_the_json_api(mcle):
    c, rest = client(mcle), gcs(mcle)
    b = make_bucket(c, "grpc-b1", location="eu", labels={"a": "b"}, versioning={"enabled": True},
                    lifecycle={"rule": [{"action": {"type_": "Delete"}, "condition": {
                        "age_days": 30, "created_before": {"year": 2020, "month": 1, "day": 2},
                        "matches_prefix": ["tmp/"]}}]})
    assert b.name == path("grpc-b1") and b.bucket_id == "grpc-b1" and b.location == "EU"
    assert b.metageneration == 1 and b.create_time and b.project.startswith("projects/")
    seen = rest.get_bucket("grpc-b1")
    assert seen.versioning_enabled and seen.labels == {"a": "b"}
    assert seen.lifecycle_rules.__next__()["condition"] == {
        "age": 30, "createdBefore": "2020-01-02", "matchesPrefix": ["tmp/"]}
    condition = c.get_bucket(name=path("grpc-b1")).lifecycle.rule[0].condition
    assert condition.age_days == 30 and condition.created_before.day == 2
    with pytest.raises(ex.AlreadyExists):
        make_bucket(c, "grpc-b1")

    update = lambda **kw: c.update_bucket(request=s2.UpdateBucketRequest(**kw))
    updated = update(bucket={"name": b.name, "labels": {"c": "d"}},
                     update_mask=field_mask_pb2.FieldMask(paths=["labels", "versioning"]),
                     if_metageneration_match=1)
    assert dict(updated.labels) == {"c": "d"} and not updated.versioning.enabled
    assert rest.get_bucket("grpc-b1").labels == {"c": "d"}
    with pytest.raises(ex.FailedPrecondition):
        update(bucket={"name": b.name}, update_mask=field_mask_pb2.FieldMask(paths=["labels"]),
               if_metageneration_match=1)
    with pytest.raises(ex.FailedPrecondition):
        c.get_bucket(request={"name": b.name, "if_metageneration_match": 9})

    rest.create_bucket("grpc-b2")
    make_bucket(c, "grpc-b3")
    pager = c.list_buckets(request={"parent": f"projects/{P}", "prefix": "grpc-b", "page_size": 2})
    assert [len(p.buckets) for p in pager.pages] == [2, 1]
    read_masked = c.get_bucket(request={"name": b.name, "read_mask": {"paths": ["name"]}})
    assert read_masked.name == b.name and not read_masked.location

    policy = c.get_iam_policy(request={"resource": b.name})
    policy.bindings.append(policy_pb2.Binding(role="roles/storage.objectViewer", members=["allUsers"]))
    c.set_iam_policy(request={"resource": b.name, "policy": policy})
    assert rest.get_bucket("grpc-b1").get_iam_policy().bindings[0]["role"] == "roles/storage.objectViewer"
    held = c.test_iam_permissions(request={"resource": b.name, "permissions": ["storage.objects.get"]})
    assert list(held.permissions) == ["storage.objects.get"]

    rest.bucket("grpc-b1").blob("x").upload_from_string(b"1")
    with pytest.raises(ex.FailedPrecondition):
        c.delete_bucket(name=b.name)
    c.delete_object(bucket=b.name, object_="x")
    with pytest.raises(ex.FailedPrecondition):
        c.delete_bucket(request={"name": b.name, "if_metageneration_match": 99})
    c.delete_bucket(name=b.name)
    with pytest.raises(ex.NotFound):
        c.get_bucket(name=b.name)


def test_objects_written_by_one_transport_are_read_by_the_other(mcle):
    c, rest = client(mcle), gcs(mcle)
    make_bucket(c, "grpc-objects")
    data = pattern(5 * MIB + 17)
    o = write(c, "grpc-objects", "dir/a b#?.bin", data)
    assert o.size == len(data) and o.bucket == path("grpc-objects") and o.generation and o.metageneration == 1
    assert o.checksums.crc32c == crc(data) and o.checksums.md5_hash == hashlib.md5(data).digest()
    blob = rest.bucket("grpc-objects").get_blob("dir/a b#?.bin")
    assert blob.generation == o.generation and blob.crc32c == base64.b64encode(o.checksums.crc32c.to_bytes(4, "big")).decode()
    assert blob.download_as_bytes(checksum="md5") == data

    got, first = read(c, "grpc-objects", "dir/a b#?.bin")
    assert got == data and first.metadata.size == len(data) and first.object_checksums.crc32c == crc(data)
    assert not first.content_range.complete_length
    for request, want in [({"read_offset": 3, "read_limit": 3 * MIB}, data[3:3 + 3 * MIB]),
                          ({"read_offset": -10}, data[-10:]),
                          ({"read_offset": -10, "read_limit": 4}, data[-10:-6]),
                          ({"read_offset": -10 * len(data)}, data),
                          ({"read_offset": len(data)}, b""),
                          ({"read_limit": 2**62}, data)]:
        got, first = read(c, "grpc-objects", "dir/a b#?.bin", **request)
        assert got == want, request
        assert first.content_range.complete_length == len(data)
    for request in [{"read_offset": len(data) + 1}, {"read_limit": -1}]:
        with pytest.raises(ex.OutOfRange):
            read(c, "grpc-objects", "dir/a b#?.bin", **request)

    rest.bucket("grpc-objects").blob("from-rest").upload_from_string(b"over rest", content_type="text/plain")
    got, first = read(c, "grpc-objects", "from-rest")
    assert got == b"over rest" and first.metadata.content_type == "text/plain"
    assert c.get_object(bucket=path("grpc-objects"), object_="from-rest").size == 9
    assert write(c, "grpc-objects", "empty", b"").size == 0
    assert read(c, "grpc-objects", "empty")[0] == b""
    with pytest.raises(ex.NotFound):
        read(c, "grpc-objects", "none")
    with pytest.raises(ex.NotFound):
        c.get_object(bucket=path("nope"), object_="x")

    with pytest.raises(ex.InvalidArgument):
        c.write_object(requests=iter([s2.WriteObjectRequest(
            write_object_spec=spec("grpc-objects", "bad"), checksummed_data={"content": b"x", "crc32c": 1},
            finish_write=True)]))
    with pytest.raises(ex.InvalidArgument):
        c.write_object(requests=iter([s2.WriteObjectRequest(
            write_object_spec=spec("grpc-objects", "bad"), checksummed_data=data_of(b"x"),
            object_checksums={"crc32c": 1}, finish_write=True)]))
    with pytest.raises(ex.InvalidArgument):
        c.write_object(requests=iter([s2.WriteObjectRequest(
            write_object_spec=spec("grpc-objects", "bad"), checksummed_data=data_of(b"x"))]))
    with pytest.raises(ex.NotFound):
        c.get_object(bucket=path("grpc-objects"), object_="bad")


def test_preconditions_versions_update_compose_rewrite(mcle):
    c, rest = client(mcle), gcs(mcle)
    b = "grpc-versions"
    make_bucket(c, b, versioning={"enabled": True})
    one = write(c, b, "k", b"one", if_generation_match=0)
    with pytest.raises(ex.FailedPrecondition):
        write(c, b, "k", b"again", if_generation_match=0)
    two = write(c, b, "k", b"two", if_generation_match=one.generation)
    assert two.generation > one.generation
    assert read(c, b, "k")[0] == b"two" and read(c, b, "k", generation=one.generation)[0] == b"one"
    for request in [{"if_generation_match": one.generation}, {"if_generation_not_match": two.generation},
                    {"if_metageneration_match": 7}]:
        with pytest.raises(ex.FailedPrecondition):
            read(c, b, "k", **request)
        with pytest.raises(ex.FailedPrecondition):
            c.get_object(request={"bucket": path(b), "object_": "k", **request})

    patch = lambda obj, paths, **kw: c.update_object(request=s2.UpdateObjectRequest(
        object_={"bucket": path(b), "name": "k", **obj},
        update_mask=field_mask_pb2.FieldMask(paths=paths), **kw))
    patch({"metadata": {"a": "1", "b": "2"}, "content_type": "text/x"}, ["metadata", "content_type"])
    after = patch({"metadata": {"c": "3"}}, ["metadata"])
    assert dict(after.metadata) == {"c": "3"} and after.content_type == "text/x" and after.metageneration == 3
    assert rest.bucket(b).get_blob("k").metadata == {"c": "3"}
    assert dict(patch({"metadata": {"d": "4"}}, ["metadata.d"]).metadata) == {"c": "3", "d": "4"}
    with pytest.raises(ex.FailedPrecondition):
        patch({}, ["content_type"], if_metageneration_match=1)

    write(c, b, "l", b"-l")
    composed = c.compose_object(request=s2.ComposeObjectRequest(
        destination={"bucket": path(b), "name": "joined", "content_type": "text/plain"},
        source_objects=[{"name": "k", "generation": one.generation}, {"name": "l"}]))
    assert composed.component_count == 2 and read(c, b, "joined")[0] == b"one-l"

    make_bucket(c, "grpc-copies")
    out = c.rewrite_object(request={"source_bucket": path(b), "source_object": "k",
                                    "source_generation": one.generation,
                                    "destination_bucket": path("grpc-copies"), "destination_name": "copy"})
    assert out.done and out.total_bytes_rewritten == 3 and out.resource.name == "copy"
    assert rest.bucket("grpc-copies").blob("copy").download_as_bytes() == b"one"
    with pytest.raises(ex.FailedPrecondition):
        c.rewrite_object(request={"source_bucket": path(b), "source_object": "k", "if_source_generation_match": 1,
                                  "destination_bucket": path("grpc-copies"), "destination_name": "copy"})

    listed = c.list_objects(request={"parent": path(b), "prefix": "k", "versions": True})
    assert [(o.name, o.generation, bool(o.delete_time)) for o in listed] == [
        ("k", two.generation, False), ("k", one.generation, True)]
    c.delete_object(bucket=path(b), object_="k")
    assert [o.name for o in c.list_objects(request={"parent": path(b), "prefix": "k"})] == []
    assert read(c, b, "k", generation=two.generation)[0] == b"two"
    c.delete_object(request={"bucket": path(b), "object_": "k", "generation": two.generation})
    with pytest.raises(ex.NotFound):
        read(c, b, "k", generation=two.generation)


def test_list_pages_prefixes_and_delimiter(mcle):
    c = client(mcle)
    make_bucket(c, "grpc-list")
    for name in ["a", "dir/1", "dir/2", "dir/sub/3", "z"]:
        write(c, "grpc-list", name, b"x")
    pager = c.list_objects(request={"parent": path("grpc-list"), "delimiter": "/", "page_size": 2})
    pages = [([o.name for o in p.objects], list(p.prefixes)) for p in pager.pages]
    assert pages == [(["a"], ["dir/"]), (["z"], [])]
    page = next(iter(c.list_objects(request={"parent": path("grpc-list"), "prefix": "dir/", "delimiter": "/"}).pages))
    assert [o.name for o in page.objects] == ["dir/1", "dir/2"] and list(page.prefixes) == ["dir/sub/"]
    between = c.list_objects(request={"parent": path("grpc-list"), "lexicographic_start": "dir/2",
                                      "lexicographic_end": "z"})
    assert [o.name for o in between] == ["dir/2", "dir/sub/3"]
    with pytest.raises(ex.InvalidArgument):
        c.list_objects(request={"parent": path("grpc-list"), "page_size": -1})


def test_resumable_upload_interrupted_and_resumed(mcle):
    c, rest = client(mcle), gcs(mcle)
    make_bucket(c, "grpc-resume")
    data = pattern(21 * MIB)
    start_ = lambda name: c.start_resumable_write(request=s2.StartResumableWriteRequest(
        write_object_spec=spec("grpc-resume", name, object_size=len(data)),
        object_checksums={"crc32c": crc(data)})).upload_id
    upload = start_("big")
    assert c.query_write_status(upload_id=upload).persisted_size == 0
    sent = 11 * MIB

    # The client goes away in the middle of the stream.
    call = c.transport.grpc_channel.stream_unary(
        "/google.storage.v2.Storage/WriteObject",
        request_serializer=s2.WriteObjectRequest.serialize,
        response_deserializer=s2.WriteObjectResponse.deserialize)
    hold = threading.Event()

    def interrupted():
        for at in range(0, sent, MIB):
            r = s2.WriteObjectRequest(write_offset=at, checksummed_data=data_of(data[at:at + MIB]))
            if at == 0:
                r.upload_id = upload
            yield r
        hold.wait(30)

    future = call.future(interrupted())
    wait_for(lambda: c.query_write_status(upload_id=upload).persisted_size >= 8 * MIB)
    time.sleep(1)  # The rest arrives: less than a flush, so held in memory.
    future.cancel()
    hold.set()
    wait_for(lambda: c.query_write_status(upload_id=upload).persisted_size == sent)
    with pytest.raises(ex.NotFound):
        c.get_object(bucket=path("grpc-resume"), object_="big")

    def rest_of(at, step=2 * MIB):
        first = True
        while at < len(data):
            r = s2.WriteObjectRequest(write_offset=at, checksummed_data=data_of(data[at:at + step]),
                                      finish_write=at + step >= len(data))
            if first:
                r.upload_id, first = upload, False
            yield r
            at += step

    with pytest.raises(ex.OutOfRange):
        c.write_object(requests=rest_of(sent + 1))
    # Data already persisted is skipped.
    done = c.write_object(requests=rest_of(sent - MIB))
    assert done.resource.size == len(data) and done.resource.checksums.crc32c == crc(data)
    assert rest.bucket("grpc-resume").blob("big").download_as_bytes() == data
    assert read(c, "grpc-resume", "big")[0] == data
    with pytest.raises(ex.NotFound):
        c.query_write_status(upload_id=upload)

    # Half-closing without finish_write reports what was persisted.
    upload = start_("half")
    half = c.write_object(requests=iter([s2.WriteObjectRequest(upload_id=upload, checksummed_data=data_of(data[:MIB]))]))
    assert half.persisted_size == MIB
    cancel = c.transport.grpc_channel.unary_unary(
        "/google.storage.v2.Storage/CancelResumableWrite",
        request_serializer=s2.types.storage.QueryWriteStatusRequest.serialize)
    cancel(s2.QueryWriteStatusRequest(upload_id=upload))
    with pytest.raises(ex.NotFound):
        c.query_write_status(upload_id=upload)


def wait_for(condition):
    deadline = time.time() + 20
    while not condition():
        assert time.time() < deadline
        time.sleep(0.05)


def test_interrupted_single_shot_leaves_nothing(mcle):
    c = client(mcle)
    make_bucket(c, "grpc-drop")
    hold = threading.Event()

    def interrupted():
        yield s2.WriteObjectRequest(write_object_spec=spec("grpc-drop", "o"), checksummed_data=data_of(pattern(MIB)))
        hold.wait(30)

    call = c.transport.grpc_channel.stream_unary(
        "/google.storage.v2.Storage/WriteObject", request_serializer=s2.WriteObjectRequest.serialize)
    future = call.future(interrupted())
    ops = lambda: [r["op"] for r in requests.get(f"{mcle}/_mcle/requests", params={"service": "storage"}).json()]
    wait_for(lambda: "objects.insert.media" in ops())
    future.cancel()
    hold.set()
    with pytest.raises(ex.NotFound):
        c.get_object(bucket=path("grpc-drop"), object_="o")
    assert not list(c.list_objects(parent=path("grpc-drop")))


def test_bidi_streams(mcle):
    c = client(mcle)
    make_bucket(c, "grpc-bidi")
    data = pattern(20 * MIB + 5)

    def writes():
        for at in range(0, len(data), 2 * MIB):
            r = s2.BidiWriteObjectRequest(write_offset=at, checksummed_data=data_of(data[at:at + 2 * MIB]),
                                          flush=at == 4 * MIB, state_lookup=at == 4 * MIB,
                                          finish_write=at + 2 * MIB >= len(data))
            if at == 0:
                r.write_object_spec = spec("grpc-bidi", "o")
            yield r

    responses = list(c.bidi_write_object(requests=writes()))
    assert responses[0].persisted_size == 6 * MIB
    assert responses[-1].resource.size == len(data) and responses[-1].resource.checksums.crc32c == crc(data)

    reads = [s2.BidiReadObjectRequest(read_object_spec={"bucket": path("grpc-bidi"), "object_": "o"},
                                      read_ranges=[{"read_offset": 1, "read_length": 3 * MIB, "read_id": 1}]),
             s2.BidiReadObjectRequest(read_ranges=[{"read_offset": -5, "read_id": 2}])]
    responses = list(c.bidi_read_object(requests=iter(reads)))
    assert responses[0].metadata.size == len(data) and responses[0].read_handle.handle
    got = {}
    for r in responses:
        for d in r.object_data_ranges:
            assert d.checksummed_data.crc32c == crc(d.checksummed_data.content)
            got[d.read_range.read_id] = got.get(d.read_range.read_id, b"") + d.checksummed_data.content
    assert got == {1: data[1:1 + 3 * MIB], 2: data[-5:]}


def test_async_multi_range_downloader(mcle):
    """The library's asyncio reader, on `BidiReadObject`."""
    for name in ["google.cloud.storage.asyncio", "google.cloud.storage._experimental.asyncio"]:
        try:
            clients = importlib.import_module(f"{name}.async_grpc_client")
            readers = importlib.import_module(f"{name}.async_multi_range_downloader")
            break
        except ImportError:
            continue
    else:
        pytest.skip("this google-cloud-storage has no asyncio gRPC client")
    make_bucket(client(mcle), "grpc-async")
    data = pattern(5 * MIB)
    write(client(mcle), "grpc-async", "o", data)

    async def run():
        from io import BytesIO
        transport = s2.StorageAsyncClient.get_transport_class("grpc_asyncio")(
            channel=grpc.aio.insecure_channel(hostport(mcle)))
        wrapper = clients.AsyncGrpcClient.__new__(clients.AsyncGrpcClient)
        wrapper._grpc_client = s2.StorageAsyncClient(transport=transport)
        # The experimental releases take the generated client itself.
        given = wrapper.grpc_client if "_experimental" in readers.__name__ else wrapper
        reader = readers.AsyncMultiRangeDownloader(given, "grpc-async", "o")
        await reader.open()
        a, b = BytesIO(), BytesIO()
        await reader.download_ranges([(0, 10, a), (3 * MIB, 0, b)])
        await reader.close()
        assert a.getvalue() == data[:10] and b.getvalue() == data[3 * MIB:]

    asyncio.run(run())


def test_notifications_fire_for_grpc_writes(mcle):
    kw = dict(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))
    pub, sub = PublisherClient(**kw), SubscriberClient(**kw)
    topic = pub.create_topic(name=f"projects/{P}/topics/grpc-events").name
    name = sub.create_subscription(name=f"projects/{P}/subscriptions/grpc-events", topic=topic).name
    c = client(mcle)
    make_bucket(c, "grpc-notify")
    gcs(mcle).bucket("grpc-notify").notification(topic_name="grpc-events", topic_project=P).create()
    write(c, "grpc-notify", "o", b"x")
    c.delete_object(bucket=path("grpc-notify"), object_="o")
    got = []

    def both():
        msgs = sub.pull(request={"subscription": name, "max_messages": 10, "return_immediately": True}
                        ).received_messages
        if msgs:
            sub.acknowledge(request={"subscription": name, "ack_ids": [m.ack_id for m in msgs]})
            got.extend(m.message.attributes["eventType"] for m in msgs)
        return len(got) >= 2

    wait_for(both)
    assert sorted(got) == ["OBJECT_DELETE", "OBJECT_FINALIZE"]


def test_iam_enforce_judges_the_full_name():
    server = start({"MCLE_IAM": "enforce"})
    url = next(server)
    try:
        c = client(url)
        for b in ["grpc-iam-a", "grpc-iam-b"]:
            make_bucket(c, b)
            for name in ["o", "secret"]:
                write(c, b, name, b"x")
        deny = iam_v2.DenyRule(
            denied_principals=["principalSet://goog/public:all"],
            denied_permissions=["storage.googleapis.com/objects.get"],
            denial_condition=expr_pb2.Expr(expression="resource.name.endsWith('/objects/secret')"))
        attach = f"cloudresourcemanager.googleapis.com%2Fprojects%2F{P}"
        iam_v2.PoliciesClient(transport="rest", credentials=AnonymousCredentials(),
                              client_options=ClientOptions(api_endpoint=url)).create_policy(request={
            "parent": f"policies/{attach}/denypolicies", "policy_id": "no-secrets",
            "policy": {"rules": [{"deny_rule": deny}]}}).result()
        # Objects of bucket a may be read, and objects written only to bucket b.
        grant = lambda role, prefix: {"role": role, "members": ["allUsers"], "condition": {
            "title": "one bucket", "expression": f"resource.name.startsWith('{path(prefix)}')"}}
        requests.post(f"{url}/v1/projects/{P}:setIamPolicy", json={"policy": {"version": 3, "bindings": [
            grant("roles/storage.objectViewer", "grpc-iam-a/"),
            grant("roles/storage.objectCreator", "grpc-iam-b"),
            grant("roles/storage.objectCreator", "grpc-iam-a/objects/made")]}}).raise_for_status()

        assert read(c, "grpc-iam-a", "o")[0] == b"x"
        assert c.get_object(bucket=path("grpc-iam-a"), object_="o").size == 1
        for bucket, name in [("grpc-iam-b", "o"), ("grpc-iam-a", "secret")]:
            with pytest.raises(ex.PermissionDenied):
                read(c, bucket, name)
            with pytest.raises(ex.PermissionDenied):
                c.get_object(bucket=path(bucket), object_=name)
            with pytest.raises(ex.PermissionDenied):
                list(c.bidi_read_object(requests=iter([s2.BidiReadObjectRequest(
                    read_object_spec={"bucket": path(bucket), "object_": name})])))
        with pytest.raises(ex.PermissionDenied):
            write(c, "grpc-iam-a", "new", b"x")
        with pytest.raises(ex.PermissionDenied):
            c.start_resumable_write(request={"write_object_spec": spec("grpc-iam-a", "new")})
        write(c, "grpc-iam-b", "new", b"x")
        # An upload is judged on the object's name, not only on its bucket.
        write(c, "grpc-iam-a", "made-by-upload", b"x")
        upload = c.start_resumable_write(request={"write_object_spec": spec("grpc-iam-b", "r")}).upload_id

        # A copy needs the source to be readable as well as the destination writable.
        copy = lambda source, name: c.rewrite_object(request={
            "source_bucket": path(source), "source_object": name,
            "destination_bucket": path("grpc-iam-b"), "destination_name": "copied"})
        assert copy("grpc-iam-a", "o").done
        for source, name in [("grpc-iam-a", "secret"), ("grpc-iam-b", "o")]:
            with pytest.raises(ex.PermissionDenied):
                copy(source, name)
        with pytest.raises(ex.PermissionDenied):
            c.compose_object(request=s2.ComposeObjectRequest(
                destination={"bucket": path("grpc-iam-b"), "name": "j"}, source_objects=[{"name": "new"}]))
        compose = lambda *sources: c.compose_object(request=s2.ComposeObjectRequest(
            destination={"bucket": path("grpc-iam-a"), "name": "made"},
            source_objects=[{"name": s} for s in sources]))
        assert compose("o", "o").size == 2
        with pytest.raises(ex.PermissionDenied):
            compose("o", "secret")
        assert c.query_write_status(upload_id=upload).persisted_size == 0

        # The same over the JSON API: copy and rewrite read their source.
        a, b = gcs(url).bucket("grpc-iam-a"), gcs(url).bucket("grpc-iam-b")
        a.copy_blob(a.blob("o"), b, "by-rest")
        b.blob("by-rewrite").rewrite(a.blob("o"))
        for source in [a.blob("secret"), b.blob("new")]:
            with pytest.raises(ex.Forbidden):
                source.bucket.copy_blob(source, b, "no")
            with pytest.raises(ex.Forbidden):
                b.blob("no").rewrite(source)
    finally:
        server.close()


def test_sandboxes_faults_and_gaps(sandbox):
    url, sb = sandbox
    meta = [("x-mcle-sandbox", sb["id"])]
    c = client(url)
    c.create_bucket(parent="projects/_", bucket_id="grpc-boxed", bucket={"project": f"projects/{P}"}, metadata=meta)
    with pytest.raises(ex.NotFound):
        c.get_bucket(name=path("grpc-boxed"))
    assert c.get_bucket(name=path("grpc-boxed"), metadata=meta).bucket_id == "grpc-boxed"

    requests.post(f"{url}/_mcle/faults", json={
        "cloud": "gcp", "service": "storage", "op": "buckets.get", "resource": "*grpc-boxed", "times": 1,
        "error": {"code": "UNAVAILABLE", "status": 503, "message": "injected"}}).raise_for_status()
    with pytest.raises(ex.ServiceUnavailable, match="injected"):
        c.get_bucket(name=path("grpc-boxed"), metadata=meta, retry=None)

    for request in [{"soft_deleted": True}, {"common_object_request_params": {"encryption_algorithm": "AES256"}}]:
        with pytest.raises(ex.MethodNotImplemented):
            c.get_object(request={"bucket": path("grpc-boxed"), "object_": "o", **request}, metadata=meta)
    with pytest.raises(ex.MethodNotImplemented):
        c.start_resumable_write(request={"write_object_spec": spec("grpc-boxed", "o", appendable=True)},
                                metadata=meta)
    with pytest.raises(ex.MethodNotImplemented):
        c.move_object(bucket=path("grpc-boxed"), source_object="a", destination_object="b", metadata=meta)


@pytest.mark.parametrize("method", ["move_object", "get_object"])
def test_strict_run_fails_on_what_is_not_served(tmp_path, method):
    script = tmp_path / "call.py"
    call = {"move_object": "c.move_object(bucket=b, source_object='a', destination_object='b')",
            "get_object": "c.get_object(request={'bucket': b, 'object_': 'o', 'soft_deleted': True})"}[method]
    script.write_text(
        "import os, grpc\n"
        "from google.cloud import _storage_v2 as s2\n"
        "from google.cloud._storage_v2.services.storage.transports import StorageGrpcTransport\n"
        "channel = grpc.insecure_channel(os.environ['PUBSUB_EMULATOR_HOST'])\n"
        "c = s2.StorageClient(transport=StorageGrpcTransport(channel=channel))\n"
        "b = 'projects/_/buckets/b'\n"
        f"try:\n    {call}\nexcept Exception:\n    pass\n")
    run = subprocess.run(
        [_binary(), "run", "--port", "0", "--strict", "--artifacts-dir", str(tmp_path), "--no-kafka", "--no-amqp",
         "--no-registry", "--no-dns", "--", sys.executable, str(script)])
    assert run.returncode == 10
