# verifies(L2): gcp/cloudresourcemanager: v3.projects.getIamPolicy, v3.projects.setIamPolicy
# verifies(L2): gcp/pubsub: projects.topics.create, projects.topics.patch, projects.topics.get
# verifies(L2): gcp/secretmanager: projects.secrets.patch
# verifies(L2): gcp/storage: buckets.patch, buckets.get
"""Clients change the parts of one resource at the same time; none of the changes may be lost."""
import uuid
from concurrent.futures import ThreadPoolExecutor

import pytest
from google.api_core.client_options import ClientOptions
from google.api_core.exceptions import Conflict
from google.auth.credentials import AnonymousCredentials
from google.cloud import resourcemanager_v3, secretmanager, storage
from google.iam.v1 import policy_pb2
from google.protobuf import field_mask_pb2
from google.pubsub_v1.services.publisher import PublisherClient
from google.pubsub_v1.types import Topic

from conftest import start

N = 16
ROUNDS = 40


@pytest.fixture(scope="module")
def mcle():
    # An emulator of its own: what these tests leave behind would show in others' listings.
    yield from start()


def rest(mcle):
    return dict(transport="rest", credentials=AnonymousCredentials(),
                client_options=ClientOptions(api_endpoint=mcle))


def at_once(change, items):
    with ThreadPoolExecutor(N) as pool:
        return list(pool.map(change, items))


def name():
    return "c" + uuid.uuid4().hex[:10]


def test_policy_bindings_added_with_etags(mcle):
    projects = resourcemanager_v3.ProjectsClient(**rest(mcle))
    for _ in range(ROUNDS // 4):
        resource = f"projects/{name()}"
        policy = projects.get_iam_policy(resource=resource)
        # A long policy makes each write slow enough for requests to overlap.
        policy.bindings.append(policy_pb2.Binding(role="roles/browser",
                                                  members=[f"user:x{i}@example.com" for i in range(200)]))
        projects.set_iam_policy(request={"resource": resource, "policy": policy})
        members = [f"user:u{i}@example.com" for i in range(8)]

        def bind(member):
            while True:
                policy = projects.get_iam_policy(resource=resource)
                policy.bindings.append(policy_pb2.Binding(role="roles/viewer", members=[member]))
                try:
                    return projects.set_iam_policy(request={"resource": resource, "policy": policy})
                except Conflict:
                    pass  # A stale etag: read again.

        at_once(bind, members)
        bound = {m for b in projects.get_iam_policy(resource=resource).bindings for m in b.members}
        assert set(members) - bound == set()


def test_topic_fields_patched_at_once(mcle):
    publisher = PublisherClient(**rest(mcle))
    for _ in range(ROUNDS):
        topic = f"projects/p1/topics/{name()}"
        publisher.create_topic(request={"name": topic, "labels": {f"l{i}": "v" * 60 for i in range(60)}})
        changes = {"labels": Topic(name=topic, labels={"a": "b"}),
                   "message_retention_duration": Topic(name=topic, message_retention_duration={"seconds": 3600}),
                   "message_storage_policy": Topic(name=topic, message_storage_policy={
                       "allowed_persistence_regions": ["us-central1"]}),
                   "kms_key_name": Topic(name=topic, kms_key_name="projects/p1/locations/l/keyRings/r/cryptoKeys/k")}
        at_once(lambda f: publisher.update_topic(topic=changes[f], update_mask=field_mask_pb2.FieldMask(paths=[f])),
                list(changes))
        got = publisher.get_topic(topic=topic)
        assert got.labels == {"a": "b"} and got.message_retention_duration.total_seconds() == 3600
        assert list(got.message_storage_policy.allowed_persistence_regions) == ["us-central1"]
        assert got.kms_key_name.endswith("/k")


def test_secret_fields_patched_at_once(mcle):
    client = secretmanager.SecretManagerServiceClient(**rest(mcle))
    for _ in range(ROUNDS):
        secret = client.create_secret(parent="projects/p1", secret_id=name(),
                                      secret={"replication": {"automatic": {}}}).name
        changes = {"labels": {"labels": {"a": "b"}}, "annotations": {"annotations": {"c": "d"}},
                   "version_destroy_ttl": {"version_destroy_ttl": {"seconds": 86400}},
                   "ttl": {"ttl": {"seconds": 86400}}}
        at_once(lambda f: client.update_secret(secret={"name": secret, **changes[f]},
                                               update_mask=field_mask_pb2.FieldMask(paths=[f])), list(changes))
        got = client.get_secret(name=secret)
        assert got.labels == {"a": "b"} and got.annotations == {"c": "d"}
        assert got.version_destroy_ttl.total_seconds() == 86400 and got.expire_time


def test_bucket_properties_patched_at_once(mcle):
    client = storage.Client(project="p1", credentials=AnonymousCredentials(), client_options={"api_endpoint": mcle})
    for _ in range(ROUNDS):
        bucket = client.create_bucket(name())

        def labels():
            b = client.bucket(bucket.name)
            b.labels = {"a": "b"}
            b.patch()

        def versioning():
            b = client.bucket(bucket.name)
            b.versioning_enabled = True
            b.patch()

        def lifecycle():
            b = client.bucket(bucket.name)
            b.add_lifecycle_delete_rule(age=30)
            b.patch()

        def website():
            b = client.bucket(bucket.name)
            b.configure_website("index.html", "404.html")
            b.patch()

        def cors():
            b = client.bucket(bucket.name)
            b.cors = [{"origin": ["*"], "method": ["GET"]}]
            b.patch()

        def storage_class():
            b = client.bucket(bucket.name)
            b.storage_class = "NEARLINE"
            b.patch()

        at_once(lambda change: change(), [labels, versioning, lifecycle, website, cors, storage_class])
        got = client.get_bucket(bucket.name)
        assert got.labels == {"a": "b"} and got.versioning_enabled and list(got.lifecycle_rules)
        assert got.cors and got.storage_class == "NEARLINE" and got._properties["website"]
