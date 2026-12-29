# verifies(L2): gcp/firestore: projects.databases.create, projects.databases.get, projects.databases.list, projects.databases.patch, projects.databases.delete
# verifies(L2): gcp/firestore: projects.databases.collectionGroups.indexes.create, projects.databases.collectionGroups.indexes.get, projects.databases.collectionGroups.indexes.list, projects.databases.collectionGroups.indexes.delete
# verifies(L2): gcp/firestore: projects.databases.collectionGroups.fields.get, projects.databases.collectionGroups.fields.list, projects.databases.collectionGroups.fields.patch
"""Firestore databases, indexes and fields through the discovery client."""
import pathlib
import uuid

import httplib2
import pytest
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

SPECS = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api"


def status(call):
    with pytest.raises(HttpError) as e:
        call.execute()
    return e.value.resp.status


def test_databases_indexes_and_fields(mcle):
    doc = (SPECS / "firestore.v1.json").read_text()
    api = build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": mcle + "/"})
    databases = api.projects().databases()
    parent = f"projects/p{uuid.uuid4().hex[:8]}"
    name = f"{parent}/databases/(default)"
    body = {"type": "FIRESTORE_NATIVE", "locationId": "nam5"}
    assert status(databases.create(parent=parent, databaseId="(default)", body={})) == 400
    assert databases.create(parent=parent, databaseId="(default)", body=body).execute()["done"]
    assert status(databases.create(parent=parent, databaseId="(default)", body=body)) == 409
    assert databases.get(name=name).execute()["type"] == "FIRESTORE_NATIVE"
    assert [d["name"] for d in databases.list(parent=parent).execute()["databases"]] == [name]

    groups = databases.collectionGroups()
    group = f"{name}/collectionGroups/users"
    fields = [{"fieldPath": "a", "order": "ASCENDING"}, {"fieldPath": "b", "order": "DESCENDING"}]
    made = groups.indexes().create(parent=group, body={"fields": fields}).execute()["response"]
    assert made.pop("@type") == "type.googleapis.com/google.firestore.admin.v1.Index"
    assert made["state"] == "READY" and groups.indexes().get(name=made["name"]).execute() == made
    assert groups.indexes().list(parent=group).execute()["indexes"] == [made]
    assert status(groups.indexes().create(parent=group, body={"fields": fields})) == 409
    assert status(groups.indexes().create(parent=group, body={"fields": fields[:1]})) == 400
    groups.indexes().delete(name=made["name"]).execute()
    assert status(groups.indexes().get(name=made["name"])) == 404

    field = f"{group}/fields/expiresAt"
    assert groups.fields().get(name=field).execute()["indexConfig"]["usesAncestorConfig"]
    groups.fields().patch(name=field, updateMask="ttlConfig", body={"ttlConfig": {}}).execute()
    assert groups.fields().get(name=field).execute()["ttlConfig"] == {"state": "ACTIVE"}
    assert [f["name"] for f in groups.fields().list(parent=group).execute()["fields"]] == [field]

    databases.patch(name=name, updateMask="deleteProtectionState",
                    body={"deleteProtectionState": "DELETE_PROTECTION_ENABLED"}).execute()
    assert status(databases.delete(name=name)) == 400
    databases.patch(name=name, updateMask="deleteProtectionState",
                    body={"deleteProtectionState": "DELETE_PROTECTION_DISABLED"}).execute()
    databases.delete(name=name).execute()
    assert status(databases.get(name=name)) == 404
