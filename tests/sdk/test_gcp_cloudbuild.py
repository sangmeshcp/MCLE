# verifies(L2): gcp/cloudbuild: projects.triggers.create, projects.triggers.get, projects.triggers.list, projects.triggers.patch, projects.triggers.delete
# verifies(L2): gcp/cloudbuild: projects.locations.triggers.create, projects.locations.triggers.get, projects.locations.triggers.list, projects.locations.triggers.patch, projects.locations.triggers.delete
"""Cloud Build triggers through Google's discovery client."""
import json
import pathlib
import uuid

import httplib2
import pytest
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

SPEC = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api" / "cloudbuild.v1.json"


@pytest.fixture
def projects(mcle):
    options = {"api_endpoint": f"{mcle}/_gcp/cloudbuild/"}
    return build_from_document(SPEC.read_text(), http=httplib2.Http(), client_options=options).projects()


def status(call):
    with pytest.raises(HttpError) as e:
        call.execute()
    return e.value.resp.status


def trigger(name):
    return {"name": name, "filename": "cloudbuild.yaml",
            "github": {"owner": "acme", "name": "app", "push": {"branch": "^main$"}}}


@pytest.mark.parametrize("regional", [False, True])
def test_triggers(projects, regional):
    project = "cb" + uuid.uuid4().hex[:8]
    if regional:
        api = projects.locations().triggers()
        parent = {"parent": f"projects/{project}/locations/us-central1"}

        def one(key):
            return {"name": f"{parent['parent']}/triggers/{key}"}

        def patched(key, body, **kw):
            return api.patch(resourceName=one(key)["name"], body=body, **kw)
    else:
        api = projects.triggers()
        parent = {"projectId": project}

        def one(key):
            return {"projectId": project, "triggerId": key}

        def patched(key, body, **kw):
            return api.patch(**one(key), body=body, **kw)

    made = api.create(**parent, body=trigger("main")).execute()
    assert made["id"] and made["createTime"] and made["resourceName"].endswith(made["id"])
    assert api.get(**one(made["id"])).execute() == made
    assert api.get(**one("main")).execute()["id"] == made["id"]
    assert status(api.create(**parent, body=trigger("main"))) == 409
    for bad in ({**trigger("two"), "build": {"steps": []}, "filename": "x"}, {"name": "none", "filename": "x"}):
        assert status(api.create(**parent, body=bad)) == 400

    api.create(**parent, body=trigger("other")).execute()
    first = api.list(**parent, pageSize=1).execute()
    rest = api.list(**parent, pageSize=1, pageToken=first["nextPageToken"]).execute()
    assert {t["name"] for t in first["triggers"] + rest["triggers"]} == {"main", "other"}

    assert patched(made["id"], {"disabled": True}, updateMask="disabled").execute()["disabled"] is True
    replaced = patched(made["id"], trigger("renamed")).execute()
    assert replaced["name"] == "renamed" and "disabled" not in replaced and replaced["id"] == made["id"]
    assert status(patched(made["id"], trigger("other"))) == 409
    api.delete(**one(made["id"])).execute()
    assert status(api.get(**one(made["id"]))) == 404
