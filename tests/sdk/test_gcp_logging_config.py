# verifies(L2): gcp/logging: billingAccounts.exclusions.create, billingAccounts.exclusions.delete, billingAccounts.exclusions.get, billingAccounts.exclusions.list, billingAccounts.exclusions.patch, billingAccounts.locations.buckets.create
# verifies(L2): gcp/logging: billingAccounts.locations.buckets.createAsync, billingAccounts.locations.buckets.delete, billingAccounts.locations.buckets.get, billingAccounts.locations.buckets.links.create, billingAccounts.locations.buckets.links.delete, billingAccounts.locations.buckets.links.get
# verifies(L2): gcp/logging: billingAccounts.locations.buckets.links.list, billingAccounts.locations.buckets.list, billingAccounts.locations.buckets.patch, billingAccounts.locations.buckets.undelete, billingAccounts.locations.buckets.updateAsync, billingAccounts.locations.buckets.views.create
# verifies(L2): gcp/logging: billingAccounts.locations.buckets.views.delete, billingAccounts.locations.buckets.views.get, billingAccounts.locations.buckets.views.list, billingAccounts.locations.buckets.views.logs.list, billingAccounts.locations.buckets.views.patch, billingAccounts.locations.get
# verifies(L2): gcp/logging: billingAccounts.locations.list, billingAccounts.locations.operations.cancel, billingAccounts.locations.operations.get, billingAccounts.locations.operations.list, billingAccounts.sinks.create, billingAccounts.sinks.delete
# verifies(L2): gcp/logging: billingAccounts.sinks.get, billingAccounts.sinks.list, billingAccounts.sinks.patch, billingAccounts.sinks.update, exclusions.create, exclusions.delete
# verifies(L2): gcp/logging: exclusions.get, exclusions.list, exclusions.patch, folders.exclusions.create, folders.exclusions.delete, folders.exclusions.get
# verifies(L2): gcp/logging: folders.exclusions.list, folders.exclusions.patch, folders.locations.buckets.create, folders.locations.buckets.createAsync, folders.locations.buckets.delete, folders.locations.buckets.get
# verifies(L2): gcp/logging: folders.locations.buckets.links.create, folders.locations.buckets.links.delete, folders.locations.buckets.links.get, folders.locations.buckets.links.list, folders.locations.buckets.list, folders.locations.buckets.patch
# verifies(L2): gcp/logging: folders.locations.buckets.undelete, folders.locations.buckets.updateAsync, folders.locations.buckets.views.create, folders.locations.buckets.views.delete, folders.locations.buckets.views.get, folders.locations.buckets.views.getIamPolicy
# verifies(L2): gcp/logging: folders.locations.buckets.views.list, folders.locations.buckets.views.logs.list, folders.locations.buckets.views.patch, folders.locations.buckets.views.setIamPolicy, folders.locations.buckets.views.testIamPermissions, folders.locations.get
# verifies(L2): gcp/logging: folders.locations.list, folders.locations.operations.cancel, folders.locations.operations.get, folders.locations.operations.list, folders.sinks.create, folders.sinks.delete
# verifies(L2): gcp/logging: folders.sinks.get, folders.sinks.list, folders.sinks.patch, folders.sinks.update, locations.buckets.create, locations.buckets.createAsync
# verifies(L2): gcp/logging: locations.buckets.delete, locations.buckets.get, locations.buckets.links.create, locations.buckets.links.delete, locations.buckets.links.get, locations.buckets.links.list
# verifies(L2): gcp/logging: locations.buckets.list, locations.buckets.patch, locations.buckets.undelete, locations.buckets.updateAsync, locations.buckets.views.create, locations.buckets.views.delete
# verifies(L2): gcp/logging: locations.buckets.views.get, locations.buckets.views.getIamPolicy, locations.buckets.views.list, locations.buckets.views.patch, locations.buckets.views.setIamPolicy, locations.buckets.views.testIamPermissions
# verifies(L2): gcp/logging: locations.get, locations.list, locations.operations.cancel, locations.operations.get, locations.operations.list, organizations.exclusions.create
# verifies(L2): gcp/logging: organizations.exclusions.delete, organizations.exclusions.get, organizations.exclusions.list, organizations.exclusions.patch, organizations.locations.buckets.create, organizations.locations.buckets.createAsync
# verifies(L2): gcp/logging: organizations.locations.buckets.delete, organizations.locations.buckets.get, organizations.locations.buckets.links.create, organizations.locations.buckets.links.delete, organizations.locations.buckets.links.get, organizations.locations.buckets.links.list
# verifies(L2): gcp/logging: organizations.locations.buckets.list, organizations.locations.buckets.patch, organizations.locations.buckets.undelete, organizations.locations.buckets.updateAsync, organizations.locations.buckets.views.create, organizations.locations.buckets.views.delete
# verifies(L2): gcp/logging: organizations.locations.buckets.views.get, organizations.locations.buckets.views.getIamPolicy, organizations.locations.buckets.views.list, organizations.locations.buckets.views.logs.list, organizations.locations.buckets.views.patch, organizations.locations.buckets.views.setIamPolicy
# verifies(L2): gcp/logging: organizations.locations.buckets.views.testIamPermissions, organizations.locations.get, organizations.locations.list, organizations.locations.operations.cancel, organizations.locations.operations.get, organizations.locations.operations.list
# verifies(L2): gcp/logging: organizations.sinks.create, organizations.sinks.delete, organizations.sinks.get, organizations.sinks.list, organizations.sinks.patch, organizations.sinks.update
# verifies(L2): gcp/logging: projects.exclusions.create, projects.exclusions.delete, projects.exclusions.get, projects.exclusions.list, projects.exclusions.patch, projects.locations.buckets.create
# verifies(L2): gcp/logging: projects.locations.buckets.createAsync, projects.locations.buckets.delete, projects.locations.buckets.get, projects.locations.buckets.links.create, projects.locations.buckets.links.delete, projects.locations.buckets.links.get
# verifies(L2): gcp/logging: projects.locations.buckets.links.list, projects.locations.buckets.list, projects.locations.buckets.patch, projects.locations.buckets.undelete, projects.locations.buckets.updateAsync, projects.locations.buckets.views.create
# verifies(L2): gcp/logging: projects.locations.buckets.views.delete, projects.locations.buckets.views.get, projects.locations.buckets.views.getIamPolicy, projects.locations.buckets.views.list, projects.locations.buckets.views.logs.list, projects.locations.buckets.views.patch
# verifies(L2): gcp/logging: projects.locations.buckets.views.setIamPolicy, projects.locations.buckets.views.testIamPermissions
# verifies(L2): gcp/logging: projects.sinks.create, projects.sinks.delete, projects.sinks.get, projects.sinks.list, projects.sinks.patch
# verifies(L2): gcp/logging: projects.sinks.update, sinks.create, sinks.delete, sinks.get, sinks.list, sinks.update
"""Cloud Logging configuration under each kind of parent, and sinks delivering entries."""
import base64
import json
import time
import uuid

import pytest
import requests
from google.auth.credentials import AnonymousCredentials
from google.cloud import logging_v2, pubsub_v1, storage
from google.cloud.logging_v2.services.config_service_v2 import ConfigServiceV2Client
from googleapiclient.discovery import build
from googleapiclient.errors import HttpError


@pytest.fixture(scope="module")
def api(mcle):
    return build("logging", "v2", client_options={"api_endpoint": mcle}, credentials=AnonymousCredentials(), static_discovery=True)


def status(call):
    with pytest.raises(HttpError) as e:
        call.execute()
    return e.value.resp.status


@pytest.mark.parametrize("kind", ["projects", "folders", "organizations", "billingAccounts"])
def test_configuration(api, kind):
    ident = str(uuid.uuid4().int)[:12]
    parent = f"{kind}/{ident}"
    root = getattr(api, kind)()

    for collection, body in [
        ("sinks", {"name": "s", "destination": "pubsub.googleapis.com/projects/p/topics/t"}),
        ("exclusions", {"name": "s", "filter": "severity<WARNING"}),
    ]:
        # `sinks.*` and `exclusions.*` also exist without a kind of parent in the path.
        for res in [getattr(root, collection)(), getattr(api, collection)()]:
            name = f"{parent}/{collection}/s"
            key = "sinkName" if collection == "sinks" else "name"
            created = res.create(parent=parent, body=body).execute()
            assert created["name"] == "s" and created["createTime"]
            assert res.get(**{key: name}).execute()["name"] == "s"
            assert [x["name"] for x in res.list(parent=parent).execute()[collection]] == ["s"]
            if hasattr(res, "patch"):
                assert res.patch(**{key: name}, updateMask="description", body={"description": "d"}).execute()["description"] == "d"
            if hasattr(res, "update"):
                changed = res.update(**{key: name}, updateMask="filter", body={"filter": "severity>=ERROR"}).execute()
                assert changed["filter"] == "severity>=ERROR"
            res.delete(**{key: name}).execute()
            assert status(res.get(**{key: name})) == 404

    locations = root.locations()
    where = f"{parent}/locations/global"
    # Another service answers `projects/*/locations` on an endpoint shared by all of them.
    if kind != "projects":
        assert locations.get(name=where).execute()["locationId"] == "global"
        assert locations.list(name=parent).execute()["locations"]

    buckets = locations.buckets()
    made = buckets.create(parent=where, bucketId="b", body={"analyticsEnabled": True}).execute()
    name = f"{where}/buckets/b"
    assert made["name"] == name and made["retentionDays"] == 30
    assert buckets.get(name=name).execute()["lifecycleState"] == "ACTIVE"
    assert name in [b["name"] for b in buckets.list(parent=where).execute()["buckets"]]
    assert buckets.patch(name=name, updateMask="retentionDays", body={"retentionDays": 60}).execute()["retentionDays"] == 60
    buckets.delete(name=name).execute()
    assert buckets.get(name=name).execute()["lifecycleState"] == "DELETE_REQUESTED"
    buckets.undelete(name=name, body={}).execute()
    later = buckets.createAsync(parent=where, bucketId="c", body={}).execute()
    assert later["done"]
    assert buckets.updateAsync(name=f"{where}/buckets/c", updateMask="description", body={"description": "d"}).execute()["done"]
    if kind != "projects":
        operations = locations.operations()
        assert operations.get(name=later["name"]).execute()["done"]
        assert operations.list(name=where).execute()["operations"]
        operations.cancel(name=later["name"], body={}).execute()

    links = buckets.links()
    assert links.create(parent=name, linkId="l", body={}).execute()["done"]
    assert links.get(name=f"{name}/links/l").execute()["bigqueryDataset"]["datasetId"].endswith("/datasets/l")
    assert links.list(parent=name).execute()["links"]
    assert links.delete(name=f"{name}/links/l").execute()["done"]

    views = buckets.views()
    view = f"{name}/views/v"
    assert views.create(parent=name, viewId="v", body={"filter": 'resource.type="gce_instance"'}).execute()["name"] == view
    assert views.get(name=view).execute()["filter"]
    assert view in [v["name"] for v in views.list(parent=name).execute()["views"]]
    assert views.patch(name=view, updateMask="description", body={"description": "d"}).execute()["description"] == "d"
    if hasattr(views, "getIamPolicy"):
        policy = {"bindings": [{"role": "roles/owner", "members": ["allUsers"]}]}
        views.setIamPolicy(resource=view, body={"policy": policy}).execute()
        assert views.getIamPolicy(resource=view, body={}).execute()["bindings"]
        asked = {"permissions": ["logging.views.access"]}
        assert views.testIamPermissions(resource=view, body=asked).execute()["permissions"]
    if hasattr(views, "logs"):
        assert "logNames" in views.logs().list(parent=view).execute()
    views.delete(name=view).execute()


@pytest.fixture
def config(mcle):
    import grpc
    from google.cloud.logging_v2.services.config_service_v2.transports.grpc import ConfigServiceV2GrpcTransport

    return ConfigServiceV2Client(transport=ConfigServiceV2GrpcTransport(channel=grpc.insecure_channel(mcle.split("://")[1])))


def test_the_client_library(config):
    project = "projects/log-" + uuid.uuid4().hex[:8]
    sink = config.create_sink(parent=project, sink={"name": "s", "destination": "storage.googleapis.com/some-bucket"})
    assert sink.writer_identity.startswith("serviceAccount:service-")
    assert [s.name for s in config.list_sinks(parent=project)] == ["s"]
    config.create_exclusion(parent=project, exclusion={"name": "e", "filter": "severity=DEBUG"})
    assert config.get_exclusion(name=f"{project}/exclusions/e").filter == "severity=DEBUG"
    bucket = config.create_bucket(request={"parent": f"{project}/locations/global", "bucket_id": "b"})
    assert bucket.retention_days == 30
    config.create_view(request={"parent": bucket.name, "view_id": "v", "view": {"filter": ""}})
    assert f"{bucket.name}/views/v" in [v.name for v in config.list_views(parent=bucket.name)]
    config.delete_sink(sink_name=f"{project}/sinks/s")


def eventually(check):
    deadline = time.time() + 10
    while True:
        got = check()
        if got or time.time() > deadline:
            return got
        time.sleep(0.05)


def test_sinks_deliver_and_exclusions_drop(mcle):
    project = "sink-" + uuid.uuid4().hex[:8]
    kw = dict(credentials=AnonymousCredentials(), client_options={"api_endpoint": mcle})
    base = f"{mcle}/v2/projects/{project}"
    topic = f"projects/{project}/topics/logs"
    subscription = f"projects/{project}/subscriptions/logs"
    pub = pubsub_v1.PublisherClient(transport="rest", **kw)
    sub = pubsub_v1.SubscriberClient(transport="rest", **kw)
    pub.create_topic(name=topic)
    sub.create_subscription(name=subscription, topic=topic)
    gcs = storage.Client(project=project, **kw)
    gcs.create_bucket(project + "-logs")
    bq = f"{mcle}/bigquery/v2/projects/{project}/datasets"
    requests.post(bq, json={"datasetReference": {"datasetId": "logs"}}, timeout=30).raise_for_status()
    for name, destination in [
        ("ps", f"pubsub.googleapis.com/{topic}"),
        ("gcs", f"storage.googleapis.com/{project}-logs"),
        ("bq", f"bigquery.googleapis.com/projects/{project}/datasets/logs"),
    ]:
        body = {"name": name, "destination": destination, "filter": "severity>=WARNING"}
        requests.post(f"{base}/sinks", json=body, timeout=30).raise_for_status()
    requests.post(f"{base}/exclusions", json={"name": "x", "filter": 'textPayload:"noise"'}, timeout=30).raise_for_status()

    client = logging_v2.Client(project=project, _use_grpc=False, **kw)
    log = client.logger("app")
    log.log_text("boom", severity="ERROR")
    log.log_text("noise", severity="ERROR")
    log.log_text("fine", severity="INFO")

    assert sorted(e.payload for e in client.list_entries() if isinstance(e.payload, str)) == ["boom", "fine"]

    got = []

    def pulled():
        for m in sub.pull(subscription=subscription, max_messages=10, return_immediately=True).received_messages:
            got.append(json.loads(m.message.data)["textPayload"])
        return len(got) >= 2

    assert eventually(pulled) and sorted(got) == ["boom", "noise"]

    def written():
        blobs = list(gcs.list_blobs(project + "-logs"))
        lines = blobs[0].download_as_text().splitlines() if blobs else []
        return (blobs, lines) if len(lines) >= 2 else None

    blobs, lines = eventually(written)
    assert blobs[0].name.startswith("app/") and blobs[0].name.endswith("_S0.json")
    assert sorted(json.loads(x)["textPayload"] for x in lines) == ["boom", "noise"]

    def tables():
        return requests.get(f"{bq}/logs/tables", timeout=30).json().get("tables")

    assert eventually(tables)[0]["tableReference"]["tableId"].startswith("app_")
