# verifies(L1): gcp/discoveryengine: projects.locations.collections.dataStores.create, projects.locations.collections.dataStores.get, projects.locations.collections.dataStores.list, projects.locations.collections.dataStores.patch, projects.locations.collections.dataStores.delete
# verifies(L1): gcp/discoveryengine: projects.locations.collections.engines.create, projects.locations.collections.engines.get, projects.locations.collections.engines.list, projects.locations.collections.engines.patch, projects.locations.collections.engines.delete
# verifies(L1): gcp/discoveryengine: projects.locations.collections.dataStores.branches.documents.create, projects.locations.collections.dataStores.branches.documents.get, projects.locations.collections.dataStores.branches.documents.list, projects.locations.collections.dataStores.branches.documents.patch, projects.locations.collections.dataStores.branches.documents.delete, projects.locations.collections.dataStores.branches.documents.import
# verifies(L1): gcp/discoveryengine: projects.locations.collections.operations.get, projects.locations.collections.operations.list
"""Vertex AI Search records through Google's discovery client; searching is refused."""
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
    return build("discoveryengine", "v1", http=httplib2.Http(), static_discovery=True, cache_discovery=False,
                 client_options={"api_endpoint": f"{base}/_gcp/discoveryengine/"}).projects().locations()


def status(call):
    with pytest.raises(HttpError) as e:
        call.execute()
    return e.value.resp.status


def test_data_stores_engines_and_documents():
    collection = f"projects/de{uuid.uuid4().hex[:8]}/locations/global/collections/default_collection"
    with started() as url:
        collections = api(url).collections()
        stores = collections.dataStores()
        store = {"displayName": "docs", "industryVertical": "GENERIC", "solutionTypes": ["SOLUTION_TYPE_SEARCH"]}
        assert status(stores.create(parent=collection, dataStoreId="s", body={})) == 400
        op = stores.create(parent=collection, dataStoreId="s", body=store).execute()
        name = op["response"]["name"]
        assert op["done"] and op["name"].startswith(collection + "/operations/")
        stores.patch(name=name, updateMask="displayName", body={"displayName": "renamed"}).execute()
        assert stores.get(name=name).execute()["displayName"] == "renamed"
        assert [s["name"] for s in stores.list(parent=collection).execute()["dataStores"]] == [name]

        documents = stores.branches().documents()
        branch = f"{name}/branches/default_branch"
        made = documents.create(parent=branch, documentId="a", body={"structData": {"title": "A"}}).execute()
        assert made["name"] == f"{name}/branches/0/documents/a" and made["id"] == "a"
        documents.patch(name=made["name"], body={"structData": {"title": "B"}}).execute()
        assert documents.get(name=made["name"]).execute()["structData"] == {"title": "B"}
        imported = documents.import_(parent=branch, body={"reconciliationMode": "FULL", "inlineSource": {
            "documents": [{"id": "x", "jsonData": "{}"}, {"id": "y", "jsonData": "{}"}]}}).execute()
        assert imported["metadata"]["successCount"] == "2"
        assert [d["id"] for d in documents.list(parent=branch).execute()["documents"]] == ["x", "y"]
        assert status(documents.import_(parent=branch, body={"gcsSource": {"inputUris": ["gs://b/o"]}})) == 400
        documents.delete(name=f"{name}/branches/0/documents/x").execute()

        engines = collections.engines()
        engine = {"displayName": "e", "solutionType": "SOLUTION_TYPE_SEARCH", "dataStoreIds": ["missing"]}
        assert status(engines.create(parent=collection, engineId="e", body=engine)) == 404
        engine["dataStoreIds"] = ["s"]
        made = engines.create(parent=collection, engineId="e", body=engine).execute()["response"]["name"]
        engines.patch(name=made, updateMask="displayName", body={"displayName": "f"}).execute()
        assert engines.get(name=made).execute()["displayName"] == "f"
        assert len(engines.list(parent=collection).execute()["engines"]) == 1
        search = engines.servingConfigs().search(servingConfig=f"{made}/servingConfigs/default_search",
                                                 body={"query": "a"})
        assert status(search) == 501

        operations = collections.operations()
        listed = operations.list(name=collection).execute()["operations"]
        assert operations.get(name=listed[0]["name"]).execute()["done"]

        assert status(stores.delete(name=name)) == 400
        engines.delete(name=made).execute()
        stores.delete(name=name).execute()
        assert status(stores.get(name=name)) == 404
        assert status(documents.list(parent=branch)) == 404


def test_allow_and_deny():
    project = "de" + uuid.uuid4().hex[:8]
    part = lambda v: base64.urlsafe_b64encode(json.dumps(v).encode()).decode().rstrip("=")

    def call(who, request):
        email = f"{who}@{project}.iam.gserviceaccount.com"
        request.headers["authorization"] = f"Bearer {part({'alg': 'RS256'})}.{part({'email': email})}.c2ln"
        return request

    with started({"MCLE_IAM": "enforce"}) as url:
        requests.post(f"{url}/v1/projects/{project}:setIamPolicy", timeout=30, json={"policy": {"bindings": [
            {"role": "roles/discoveryengine.viewer",
             "members": [f"serviceAccount:viewer@{project}.iam.gserviceaccount.com"]}]}}).raise_for_status()
        stores = api(url).collections().dataStores()
        parent = f"projects/{project}/locations/global/collections/default_collection"
        call("viewer", stores.list(parent=parent)).execute()
        assert status(call("viewer", stores.create(parent=parent, dataStoreId="s", body={}))) == 403
        assert status(call("stranger", stores.list(parent=parent))) == 403
