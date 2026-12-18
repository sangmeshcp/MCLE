# verifies(L2): gcp/pubsub: projects.topics.create, projects.topics.get, projects.topics.list, projects.topics.patch, projects.topics.delete
# verifies(L2): gcp/pubsub: projects.topics.getIamPolicy, projects.topics.setIamPolicy, projects.topics.testIamPermissions
# verifies(L2): gcp/pubsub: projects.subscriptions.create, projects.subscriptions.get, projects.subscriptions.list, projects.subscriptions.patch, projects.subscriptions.delete
# verifies(L2): gcp/pubsub: projects.subscriptions.getIamPolicy, projects.subscriptions.setIamPolicy, projects.subscriptions.testIamPermissions
import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.iam.v1 import iam_policy_pb2, policy_pb2
from google.protobuf import field_mask_pb2
from google.pubsub_v1.services.publisher import PublisherClient
from google.pubsub_v1.services.subscriber import SubscriberClient
from google.pubsub_v1.types import PushConfig, Subscription, Topic


@pytest.fixture
def clients(mcle):
    kw = dict(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))
    return PublisherClient(**kw), SubscriberClient(**kw)


def test_topic_lifecycle(clients):
    pub, _ = clients
    t = pub.create_topic(request={"name": "projects/adm/topics/t1", "labels": {"env": "dev"}})
    assert t.name == "projects/adm/topics/t1" and dict(t.labels) == {"env": "dev"}
    with pytest.raises(ex.Conflict):
        pub.create_topic(name="projects/adm/topics/t1")
    pub.create_topic(name="projects/adm/topics/t2")

    assert dict(pub.get_topic(topic="projects/adm/topics/t1").labels) == {"env": "dev"}
    with pytest.raises(ex.NotFound):
        pub.get_topic(topic="projects/adm/topics/missing")

    names = sorted(x.name for x in pub.list_topics(project="projects/adm"))
    assert names == ["projects/adm/topics/t1", "projects/adm/topics/t2"]
    assert list(pub.list_topics(project="projects/other")) == []
    page = pub.list_topics(request={"project": "projects/adm", "page_size": 1})
    assert len(page.topics) == 1 and page.next_page_token
    assert sorted(x.name for x in pub.list_topics(request={"project": "projects/adm", "page_size": 1})) == names

    out = pub.update_topic(request={
        "topic": {"name": "projects/adm/topics/t1", "labels": {"env": "prod", "team": "a"}},
        "update_mask": field_mask_pb2.FieldMask(paths=["labels"])})
    assert dict(out.labels) == {"env": "prod", "team": "a"}
    assert dict(pub.get_topic(topic="projects/adm/topics/t1").labels) == {"env": "prod", "team": "a"}
    with pytest.raises(ex.NotFound):
        pub.update_topic(request={"topic": {"name": "projects/adm/topics/missing", "labels": {"a": "b"}},
                                  "update_mask": field_mask_pb2.FieldMask(paths=["labels"])})

    pub.delete_topic(topic="projects/adm/topics/t2")
    with pytest.raises(ex.NotFound):
        pub.get_topic(topic="projects/adm/topics/t2")
    with pytest.raises(ex.NotFound):
        pub.delete_topic(topic="projects/adm/topics/t2")


def test_subscription_lifecycle(clients):
    pub, sub = clients
    pub.create_topic(name="projects/adm/topics/src")
    s = sub.create_subscription(request={"name": "projects/adm/subscriptions/s1", "topic": "projects/adm/topics/src",
                                         "ack_deadline_seconds": 30, "labels": {"a": "1"}})
    assert s.name == "projects/adm/subscriptions/s1" and s.topic == "projects/adm/topics/src"
    assert s.ack_deadline_seconds == 30 and dict(s.labels) == {"a": "1"}
    with pytest.raises(ex.Conflict):
        sub.create_subscription(name="projects/adm/subscriptions/s1", topic="projects/adm/topics/src")
    with pytest.raises(ex.NotFound):
        sub.create_subscription(name="projects/adm/subscriptions/bad", topic="projects/adm/topics/none")

    d = sub.create_subscription(name="projects/adm/subscriptions/s2", topic="projects/adm/topics/src")
    assert d.ack_deadline_seconds == 10
    assert sub.get_subscription(subscription="projects/adm/subscriptions/s1").ack_deadline_seconds == 30
    with pytest.raises(ex.NotFound):
        sub.get_subscription(subscription="projects/adm/subscriptions/missing")

    assert sorted(x.name for x in sub.list_subscriptions(project="projects/adm")) == [
        "projects/adm/subscriptions/s1", "projects/adm/subscriptions/s2"]
    assert list(sub.list_subscriptions(project="projects/other")) == []
    paged = sub.list_subscriptions(request={"project": "projects/adm", "page_size": 1})
    assert len(paged.subscriptions) == 1 and paged.next_page_token

    out = sub.update_subscription(request={
        "subscription": {"name": "projects/adm/subscriptions/s1", "ack_deadline_seconds": 60,
                         "push_config": {"push_endpoint": "http://127.0.0.1:9/push"}},
        "update_mask": field_mask_pb2.FieldMask(paths=["ack_deadline_seconds", "push_config"])})
    assert out.ack_deadline_seconds == 60 and out.push_config.push_endpoint == "http://127.0.0.1:9/push"
    got = sub.get_subscription(subscription="projects/adm/subscriptions/s1")
    assert got.ack_deadline_seconds == 60 and dict(got.labels) == {"a": "1"}
    with pytest.raises(ex.NotFound):
        sub.update_subscription(request={
            "subscription": {"name": "projects/adm/subscriptions/missing", "ack_deadline_seconds": 20},
            "update_mask": field_mask_pb2.FieldMask(paths=["ack_deadline_seconds"])})

    sub.delete_subscription(subscription="projects/adm/subscriptions/s2")
    with pytest.raises(ex.NotFound):
        sub.get_subscription(subscription="projects/adm/subscriptions/s2")
    with pytest.raises(ex.NotFound):
        sub.delete_subscription(subscription="projects/adm/subscriptions/s2")


def test_deleting_a_topic_detaches_its_subscriptions(clients):
    pub, sub = clients
    pub.create_topic(name="projects/adm/topics/gone")
    sub.create_subscription(name="projects/adm/subscriptions/orphan", topic="projects/adm/topics/gone")
    pub.delete_topic(topic="projects/adm/topics/gone")
    assert sub.get_subscription(subscription="projects/adm/subscriptions/orphan").topic == "_deleted-topic_"


def test_iam_policies(clients):
    pub, sub = clients
    pub.create_topic(name="projects/adm/topics/iam")
    sub.create_subscription(name="projects/adm/subscriptions/iam", topic="projects/adm/topics/iam")
    cases = ((pub, "projects/adm/topics/iam", "pubsub.topics.publish"),
             (sub, "projects/adm/subscriptions/iam", "pubsub.subscriptions.consume"))
    for client, res, perm in cases:
        assert list(client.get_iam_policy(request={"resource": res}).bindings) == []
        perms = client.test_iam_permissions(request={"resource": res, "permissions": [perm]})
        assert set(perms.permissions) <= {perm}
    for client, res, perm in cases:
        pol = policy_pb2.Policy(bindings=[policy_pb2.Binding(role="roles/pubsub.viewer", members=["user:a@example.com"])])
        out = client.set_iam_policy(request={"resource": res, "policy": pol})
        assert [(b.role, list(b.members)) for b in out.bindings] == [("roles/pubsub.viewer", ["user:a@example.com"])]
        assert [(b.role, list(b.members)) for b in client.get_iam_policy(request={"resource": res}).bindings] == [
            ("roles/pubsub.viewer", ["user:a@example.com"])]
        missing = res + "-missing"
        with pytest.raises(ex.NotFound):
            client.get_iam_policy(request={"resource": missing})
        with pytest.raises(ex.NotFound):
            client.set_iam_policy(request={"resource": missing, "policy": pol})
        with pytest.raises(ex.NotFound):
            client.test_iam_permissions(request={"resource": missing, "permissions": [perm]})
