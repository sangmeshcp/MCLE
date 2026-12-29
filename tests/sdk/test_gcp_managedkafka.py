# verifies(L2): gcp/managedkafka: projects.locations.clusters.create, projects.locations.clusters.get, projects.locations.clusters.list, projects.locations.clusters.patch, projects.locations.clusters.delete
# verifies(L2): gcp/managedkafka: projects.locations.clusters.topics.create, projects.locations.clusters.topics.get, projects.locations.clusters.topics.list, projects.locations.clusters.topics.patch, projects.locations.clusters.topics.delete
# verifies(L2): gcp/managedkafka: projects.locations.clusters.consumerGroups.get, projects.locations.clusters.consumerGroups.list, projects.locations.clusters.consumerGroups.patch, projects.locations.clusters.consumerGroups.delete
# verifies(L2): gcp/managedkafka: projects.locations.operations.get, projects.locations.operations.list, projects.locations.operations.cancel, projects.locations.operations.delete
"""Managed Kafka through Google's discovery client, with its topics used by a Kafka client."""
import base64
import contextlib
import json
import pathlib
import uuid

import httplib2
import pytest
import requests
from confluent_kafka import Consumer, Producer
from confluent_kafka.admin import AdminClient
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

from conftest import start

started = contextlib.contextmanager(start)
SPEC = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api" / "managedkafka.v1.json"
CLUSTER = {
    "capacityConfig": {"vcpuCount": "3", "memoryBytes": str(3 << 30)},
    "gcpConfig": {"accessConfig": {"networkConfigs": [{"subnet": "projects/p/regions/us-central1/subnetworks/s"}]}},
}


def api(base):
    doc = SPEC.read_text()
    return build_from_document(doc, http=httplib2.Http(),
                               client_options={"api_endpoint": f"{base}/_gcp/managedkafka/"}).projects().locations()


def status(call):
    with pytest.raises(HttpError) as e:
        call.execute()
    return e.value.resp.status, json.loads(e.value.content)["error"]["status"]


def test_cluster_topics_are_the_listeners():
    project = "mk" + uuid.uuid4().hex[:8]
    parent = f"projects/{project}/locations/us-central1"
    with started() as url:
        kafka = api(url)
        clusters = kafka.clusters()
        assert status(clusters.create(parent=parent, clusterId="c", body={}))[1] == "INVALID_ARGUMENT"
        op = clusters.create(parent=parent, clusterId="c", body=CLUSTER).execute()
        assert op["done"]
        name = op["response"]["name"]
        cluster = clusters.get(name=name).execute()
        assert cluster["state"] == "ACTIVE"
        bootstrap = cluster["bootstrapAddress"]
        assert status(clusters.create(parent=parent, clusterId="c", body=CLUSTER))[1] == "ALREADY_EXISTS"
        clusters.patch(name=name, updateMask="labels", body={"labels": {"env": "dev"}}).execute()
        assert clusters.get(name=name).execute()["labels"] == {"env": "dev"}
        assert [c["name"] for c in clusters.list(parent=parent).execute()["clusters"]] == [name]

        topics = clusters.topics()
        body = {"partitionCount": 2, "replicationFactor": 3, "configs": {"cleanup.policy": "compact"}}
        topic = topics.create(parent=name, topicId="orders", body=body).execute()
        assert topic == {"name": f"{name}/topics/orders", **body}
        assert status(topics.create(parent=name, topicId="orders", body=body))[1] == "ALREADY_EXISTS"
        assert status(topics.create(parent=name, topicId="bad", body={
            **body, "configs": {"no.such": "1"}}))[1] == "INVALID_ARGUMENT"
        listed = AdminClient({"bootstrap.servers": bootstrap}).list_topics(timeout=20).topics
        assert len(listed["orders"].partitions) == 2

        producer = Producer({"bootstrap.servers": bootstrap})
        producer.produce("orders", b"one", partition=0)
        producer.produce("by-client", b"two")
        assert producer.flush(20) == 0
        consumer = Consumer({"bootstrap.servers": bootstrap, "group.id": "workers",
                             "auto.offset.reset": "earliest", "enable.auto.commit": False})
        consumer.subscribe(["orders"])
        message = None
        for _ in range(200):
            m = consumer.poll(0.1)
            if m is not None and m.error() is None:
                message = m
                break
        assert message.value() == b"one"
        consumer.commit(message=message, asynchronous=False)
        consumer.close()
        names = [t["name"].rsplit("/", 1)[1] for t in topics.list(parent=name).execute()["topics"]]
        assert names == ["by-client", "orders"]

        topics.patch(name=topic["name"], updateMask="partitionCount", body={"partitionCount": 4}).execute()
        assert topics.get(name=topic["name"]).execute()["partitionCount"] == 4
        assert status(topics.patch(name=topic["name"], updateMask="partitionCount",
                                   body={"partitionCount": 1}))[1] == "INVALID_ARGUMENT"

        groups = clusters.consumerGroups()
        group = groups.get(name=f"{name}/consumerGroups/workers").execute()
        assert group["topics"][topic["name"]]["partitions"]["0"]["offset"] == "1"
        groups.patch(name=group["name"], updateMask="topics", body={
            "topics": {topic["name"]: {"partitions": {"0": {"offset": "0"}}}}}).execute()
        listed = groups.list(parent=name).execute()["consumerGroups"]
        assert listed[0]["topics"][topic["name"]]["partitions"]["0"]["offset"] == "0"
        groups.delete(name=group["name"]).execute()
        assert status(groups.get(name=group["name"]))[0] == 404

        topics.delete(name=f"{name}/topics/by-client").execute()
        assert status(topics.get(name=f"{name}/topics/by-client"))[0] == 404

        operations = kafka.operations()
        assert operations.get(name=op["name"]).execute()["done"]
        assert op["name"] in [o["name"] for o in operations.list(name=parent).execute()["operations"]]
        operations.cancel(name=op["name"], body={}).execute()
        operations.delete(name=op["name"]).execute()

        clusters.delete(name=name).execute()
        assert status(clusters.get(name=name))[0] == 404
        assert "orders" not in AdminClient({"bootstrap.servers": bootstrap}).list_topics(timeout=20).topics


def test_allow_and_deny():
    project = "mk" + uuid.uuid4().hex[:8]
    part = lambda v: base64.urlsafe_b64encode(json.dumps(v).encode()).decode().rstrip("=")

    def bearer(who):
        email = f"{who}@{project}.iam.gserviceaccount.com"
        return email, {"authorization": f"Bearer {part({'alg': 'RS256'})}.{part({'email': email})}.c2ln"}

    def call(headers, request):
        request.headers.update(headers)
        return request

    with started({"MCLE_IAM": "enforce"}) as url:
        viewer, headers = bearer("viewer")
        requests.post(f"{url}/v1/projects/{project}:setIamPolicy", timeout=30, json={"policy": {"bindings": [
            {"role": "roles/managedkafka.viewer", "members": [f"serviceAccount:{viewer}"]}]}}).raise_for_status()
        clusters = api(url).clusters()
        parent = f"projects/{project}/locations/us-central1"
        call(headers, clusters.list(parent=parent)).execute()
        assert status(call(headers, clusters.create(parent=parent, clusterId="c", body=CLUSTER)))[0] == 403
        assert status(call(bearer("stranger")[1], clusters.list(parent=parent)))[0] == 403
