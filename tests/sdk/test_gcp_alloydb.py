# verifies(L2): gcp/alloydb: projects.locations.clusters.create, projects.locations.clusters.get, projects.locations.clusters.list, projects.locations.clusters.patch, projects.locations.clusters.delete
# verifies(L2): gcp/alloydb: projects.locations.clusters.instances.create, projects.locations.clusters.instances.get, projects.locations.clusters.instances.list, projects.locations.clusters.instances.patch, projects.locations.clusters.instances.delete
# verifies(L2): gcp/alloydb: projects.locations.clusters.instances.restart, projects.locations.clusters.instances.getConnectionInfo
# verifies(L2): gcp/alloydb: projects.locations.clusters.users.create, projects.locations.clusters.users.get, projects.locations.clusters.users.list, projects.locations.clusters.users.patch, projects.locations.clusters.users.delete
# verifies(L2): gcp/alloydb: projects.locations.operations.get, projects.locations.operations.list, projects.locations.operations.cancel, projects.locations.operations.delete
"""AlloyDB through Google's discovery client, with the primary backed by an external PostgreSQL."""
import base64
import contextlib
import json
import uuid

import httplib2
import pytest
import requests
from googleapiclient.discovery import build
from googleapiclient.errors import HttpError

from conftest import start

started = contextlib.contextmanager(start)


def api(base):
    return build("alloydb", "v1", http=httplib2.Http(), static_discovery=True, cache_discovery=False,
                 client_options={"api_endpoint": f"{base}/_gcp/alloydb/"}).projects().locations()


def status(call):
    with pytest.raises(HttpError) as e:
        call.execute()
    return e.value.resp.status, json.loads(e.value.content)["error"]["status"]


def test_cluster_primary_pool_and_users():
    project = "al" + uuid.uuid4().hex[:8]
    parent = f"projects/{project}/locations/us-central1"
    with started({"MCLE_EXTERNAL_POSTGRES_URL": "postgres://ext:extpw@127.0.0.1:6543/extdb"}) as url:
        alloy = api(url)
        clusters = alloy.clusters()
        network = {"networkConfig": {"network": f"projects/{project}/global/networks/default"}}
        assert status(clusters.create(parent=parent, clusterId="c", body=network))[1] == "INVALID_ARGUMENT"
        body = {**network, "initialUser": {"password": "s3cret-pw"}}
        op = clusters.create(parent=parent, clusterId="c", body=body).execute()
        name = op["response"]["name"]
        cluster = clusters.get(name=name).execute()
        assert cluster["state"] == "READY" and cluster["databaseVersion"] == "POSTGRES_17"
        assert "initialUser" not in cluster
        clusters.patch(name=name, updateMask="labels", body={"labels": {"a": "b"}}).execute()
        assert [c["labels"] for c in clusters.list(parent=parent).execute()["clusters"]] == [{"a": "b"}]

        instances = clusters.instances()
        pool = {"instanceType": "READ_POOL", "readPoolConfig": {"nodeCount": 2}}
        assert status(instances.create(parent=name, instanceId="r", body=pool))[1] == "FAILED_PRECONDITION"
        primary = instances.create(parent=name, instanceId="p",
                                   body={"instanceType": "PRIMARY", "machineConfig": {"cpuCount": 2}}).execute()
        primary = primary["response"]
        assert primary["ipAddress"] == "127.0.0.1" and primary["state"] == "READY"
        second = instances.create(parent=name, instanceId="p2", body={"instanceType": "PRIMARY"})
        assert status(second)[1] == "FAILED_PRECONDITION"
        read = instances.create(parent=name, instanceId="r", body=pool).execute()["response"]
        assert read["ipAddress"] == "127.0.0.1"
        instances.patch(name=read["name"], updateMask="readPoolConfig.nodeCount",
                        body={"readPoolConfig": {"nodeCount": 3}}).execute()
        assert instances.get(name=read["name"]).execute()["readPoolConfig"]["nodeCount"] == 3
        assert len(instances.list(parent=name).execute()["instances"]) == 2
        info = instances.getConnectionInfo(parent=primary["name"]).execute()
        assert info["ipAddress"] == "127.0.0.1" and info["instanceUid"] == primary["uid"]
        assert instances.restart(name=primary["name"], body={}).execute()["done"]

        users = clusters.users()
        user = users.create(parent=name, userId="app", body={"password": "pw-12345"}).execute()
        assert user["userType"] == "ALLOYDB_BUILT_IN" and "password" not in user
        users.patch(name=user["name"], updateMask="password,databaseRoles",
                    body={"password": "pw-67890", "databaseRoles": ["alloydbsuperuser"]}).execute()
        got = users.get(name=user["name"]).execute()
        assert got["databaseRoles"] == ["alloydbsuperuser"] and "password" not in got
        assert [u["name"] for u in users.list(parent=name).execute()["users"]] == [user["name"]]
        users.delete(name=user["name"]).execute()

        operations = alloy.operations()
        listed = operations.list(name=parent).execute()["operations"]
        assert operations.get(name=listed[0]["name"]).execute()["done"]
        operations.cancel(name=listed[0]["name"], body={}).execute()
        operations.delete(name=listed[0]["name"]).execute()

        assert status(instances.delete(name=primary["name"]))[1] == "FAILED_PRECONDITION"
        assert status(clusters.delete(name=name))[1] == "FAILED_PRECONDITION"
        instances.delete(name=read["name"]).execute()
        clusters.delete(name=name, force=True).execute()
        assert status(clusters.get(name=name))[0] == 404
        assert status(instances.get(name=primary["name"]))[0] == 404


def test_allow_and_deny():
    project = "al" + uuid.uuid4().hex[:8]
    part = lambda v: base64.urlsafe_b64encode(json.dumps(v).encode()).decode().rstrip("=")

    def call(who, request):
        email = f"{who}@{project}.iam.gserviceaccount.com"
        request.headers["authorization"] = f"Bearer {part({'alg': 'RS256'})}.{part({'email': email})}.c2ln"
        return request

    with started({"MCLE_IAM": "enforce"}) as url:
        requests.post(f"{url}/v1/projects/{project}:setIamPolicy", timeout=30, json={"policy": {"bindings": [
            {"role": "roles/alloydb.viewer",
             "members": [f"serviceAccount:viewer@{project}.iam.gserviceaccount.com"]}]}}).raise_for_status()
        clusters = api(url).clusters()
        parent = f"projects/{project}/locations/us-central1"
        call("viewer", clusters.list(parent=parent)).execute()
        assert status(call("viewer", clusters.create(parent=parent, clusterId="c", body={})))[0] == 403
        assert status(call("stranger", clusters.list(parent=parent)))[0] == 403
