# verifies(L2): gcp/cloudasset: searchAllResources, assets.list
"""Cloud Asset Inventory through Google's discovery client."""
import base64
import json
import pathlib
import time
import urllib.request
import uuid

import httplib2
import pytest
from conftest import start
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

SPEC = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api" / "cloudasset.v1.json"


def send(url, path, body=None, method=None, token=None):
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    ask = urllib.request.Request(f"{url}/_gcp/{path}", None if body is None else json.dumps(body).encode(),
                                 headers, method=method)
    with urllib.request.urlopen(ask) as r:
        return json.loads(r.read() or b"{}")


def api(url):
    options = {"api_endpoint": f"{url}/_gcp/cloudasset/"}
    return build_from_document(SPEC.read_text(), http=httplib2.Http(), client_options=options)


def seed(url, project):
    send(url, f"pubsub/v1/projects/{project}/topics/orders", {"labels": {"env": "prod"}}, "PUT")
    send(url, f"pubsub/v1/projects/{project}/subscriptions/work",
         {"topic": f"projects/{project}/topics/orders"}, "PUT")
    send(url, f"storage/storage/v1/b?project={project}", {"name": f"{project}-data", "location": "EU"})
    send(url, f"secretmanager/v1/projects/{project}/secrets?secretId=key", {"replication": {"automatic": {}}})
    send(url, f"iam/v1/projects/{project}/serviceAccounts", {"accountId": "worker-one"})
    send(url, f"compute/compute/v1/projects/{project}/global/networks",
         {"name": "net", "autoCreateSubnetworks": False})
    send(url, f"compute/compute/v1/projects/{project}/regions/us-central1/subnetworks",
         {"name": "sub", "network": f"projects/{project}/global/networks/net", "ipCidrRange": "10.0.0.0/24"})
    send(url, f"dns/dns/v1/projects/{project}/managedZones",
         {"name": "zone", "dnsName": "example.test.", "description": "d"})
    send(url, f"bigquery/bigquery/v2/projects/{project}/datasets",
         {"datasetReference": {"datasetId": "sales"}, "labels": {"env": "prod"}})
    send(url, f"servicedirectory/v1/projects/{project}/locations/us-central1/namespaces?namespaceId=shop", {})


def refused(call, status, text=""):
    with pytest.raises(HttpError) as e:
        call.execute()
    body = json.loads(e.value.content)["error"]
    assert (e.value.resp.status, text in body["message"]) == (status, True), body


def test_search_and_list(mcle):
    project = "ca" + uuid.uuid4().hex[:8]
    seed(mcle, project)
    asset = api(mcle)
    scope = f"projects/{project}"

    def search(**asked):
        return asset.v1().searchAllResources(scope=scope, **asked).execute().get("results", [])

    found = {r["assetType"]: r for r in search()}
    assert set(found) == {
        "pubsub.googleapis.com/Topic", "pubsub.googleapis.com/Subscription", "storage.googleapis.com/Bucket",
        "secretmanager.googleapis.com/Secret", "iam.googleapis.com/ServiceAccount",
        "compute.googleapis.com/Network", "compute.googleapis.com/Subnetwork", "dns.googleapis.com/ManagedZone",
        "bigquery.googleapis.com/Dataset", "servicedirectory.googleapis.com/Namespace"}, found
    topic = found["pubsub.googleapis.com/Topic"]
    assert topic["name"] == f"//pubsub.googleapis.com/projects/{project}/topics/orders"
    assert (topic["location"], topic["labels"], topic["displayName"]) == ("global", {"env": "prod"}, "orders")
    assert topic["project"].startswith("projects/") and topic["project"] != scope
    assert found["storage.googleapis.com/Bucket"]["name"] == f"//storage.googleapis.com/{project}-data"
    assert found["storage.googleapis.com/Bucket"]["location"] == "eu"
    assert found["compute.googleapis.com/Subnetwork"]["name"] == (
        f"//compute.googleapis.com/projects/{project}/regions/us-central1/subnetworks/sub")
    assert found["compute.googleapis.com/Subnetwork"]["location"] == "us-central1"
    assert found["servicedirectory.googleapis.com/Namespace"]["location"] == "us-central1"

    assert sorted(r["displayName"] for r in search(query="labels.env=prod")) == ["orders", "sales"]
    assert [r["assetType"] for r in search(query="orders", assetTypes=["pubsub.googleapis.com/Topic"])] == [
        "pubsub.googleapis.com/Topic"]
    assert len(search(assetTypes=["compute.googleapis.com.*"])) == 2
    assert len(search(query="location:us-central1")) == 2
    first = asset.v1().searchAllResources(scope=scope, pageSize=3).execute()
    rest = search(pageSize=100, pageToken=first["nextPageToken"])
    assert len(first["results"]) == 3 and len(rest) == len(found) - 3

    refused(asset.v1().searchAllResources(scope=scope, query="a OR b"), 400, "MCLE supports queries")
    refused(asset.v1().searchAllResources(scope=scope, orderBy="name"), 400, "orderBy")
    refused(asset.v1().searchAllResources(scope="organizations/1"), 400, "project")
    refused(asset.v1().searchAllResources(scope=scope, assetTypes=["run.googleapis.com/Service"]), 400, "run")

    listed = asset.assets().list(parent=scope, contentType="RESOURCE",
                                 assetTypes=["pubsub.googleapis.com/Topic"]).execute()
    [one] = listed["assets"]
    assert one["resource"]["data"]["name"] == f"projects/{project}/topics/orders"
    assert one["ancestors"] == [topic["project"]] and listed["readTime"]
    assert "resource" not in asset.assets().list(parent=scope).execute()["assets"][0]
    refused(asset.assets().list(parent=scope, contentType="IAM_POLICY"), 400, "contentType")


def test_every_type_of_this_build_can_be_listed(mcle):
    project = "ce" + uuid.uuid4().hex[:8]
    assert api(mcle).v1().searchAllResources(scope=f"projects/{project}").execute().get("results", []) == []
    zone = f"projects/{project}/locations/us-central1-a"
    send(mcle, f"file/v1/{zone}/instances?instanceId=fs",
         {"tier": "BASIC_HDD", "fileShares": [{"name": "share", "capacityGb": "1024"}],
          "networks": [{"network": "default"}]})
    send(mcle, f"compute/compute/v1/projects/{project}/zones/us-central1-a/disks", {"name": "data", "sizeGb": "10"})
    send(mcle, f"compute/compute/v1/projects/{project}/regions/us-central1/addresses", {"name": "ip"})
    send(mcle, f"compute/compute/v1/projects/{project}/global/firewalls",
         {"name": "fw", "network": "global/networks/default", "allowed": [{"IPProtocol": "tcp", "ports": ["22"]}]})
    send(mcle, f"compute/compute/v1/projects/{project}/zones/us-central1-a/instances",
         {"name": "vm", "machineType": "zones/us-central1-a/machineTypes/e2-micro",
          "disks": [{"boot": True, "initializeParams": {
              "sourceImage": "projects/debian-cloud/global/images/family/debian-12"}}],
          "networkInterfaces": [{"network": "global/networks/default"}], "labels": {"role": "web"}})
    send(mcle, f"privateca/v1/projects/{project}/locations/us-central1/caPools?caPoolId=pool", {"tier": "DEVOPS"})
    found = api(mcle).v1().searchAllResources(scope=f"projects/{project}").execute()["results"]
    held = {(r["assetType"], r["name"].split("/")[-1], r["location"]) for r in found}
    assert {("compute.googleapis.com/Instance", "vm", "us-central1-a"),
            ("compute.googleapis.com/Disk", "data", "us-central1-a"),
            ("compute.googleapis.com/Address", "ip", "us-central1"),
            ("compute.googleapis.com/Firewall", "fw", "global"),
            ("file.googleapis.com/Instance", "fs", "us-central1-a"),
            ("privateca.googleapis.com/CaPool", "pool", "us-central1")} <= held, held
    vm = [r for r in found if r["assetType"] == "compute.googleapis.com/Instance"][0]
    assert (vm["state"], vm["labels"]) == ("RUNNING", {"role": "web"})


def test_enforced_iam(tmp_path):
    for url in start({"MCLE_IAM": "enforce"}):
        def jwt(email):
            part = lambda d: base64.urlsafe_b64encode(json.dumps(d).encode()).rstrip(b"=").decode()
            claims = {"email": email, "iss": "https://accounts.google.com", "exp": int(time.time()) + 600}
            return f"{part({'alg': 'RS256'})}.{part(claims)}.sig"

        project = "cx" + uuid.uuid4().hex[:8]

        def account(who):
            email = f"{who}@{project}.iam.gserviceaccount.com"
            return f"serviceAccount:{email}", jwt(email)

        (owner, root), (viewer, looks), (_, stranger) = account("owner"), account("viewer"), account("stranger")
        bindings = [{"role": "roles/owner", "members": [owner]},
                    {"role": "roles/cloudasset.viewer", "members": [viewer]}]
        send(url, f"cloudresourcemanager/v1/projects/{project}:setIamPolicy", {"policy": {"bindings": bindings}})
        path = f"cloudasset/v1/projects/{project}:searchAllResources?assetTypes=pubsub.googleapis.com/Topic"
        assert send(url, path, token=root).get("results", []) == []
        # Seeing the inventory does not give the right to list what is in it.
        for token in (stranger, looks):
            with pytest.raises(urllib.error.HTTPError) as e:
                send(url, path, token=token)
            assert e.value.code == 403
