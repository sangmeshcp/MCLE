# verifies(L2): gcp/logging: projects.sinks.patch
"""sinks.patch through the discovery client built from the vendored logging/v2 document."""
import pathlib
import uuid

import httplib2
import pytest
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

SPECS = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api"


@pytest.fixture
def sinks(mcle):
    doc = (SPECS / "logging.v2.json").read_text()
    svc = build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": mcle + "/"})
    return svc.projects().sinks()


def status(call):
    with pytest.raises(HttpError) as e:
        call.execute()
    return e.value.resp.status


def test_sink_patch(sinks):
    parent = f"projects/p{uuid.uuid4().hex[:8]}"
    name = f"{parent}/sinks/errors"
    dest = "storage.googleapis.com/archive"
    created = sinks.create(parent=parent, body={"name": "errors", "destination": dest, "filter": "severity>=ERROR"}).execute()

    patched = sinks.patch(sinkName=name, updateMask="filter", body={"filter": "severity>=WARNING"}).execute()
    assert patched["filter"] == "severity>=WARNING" and patched["destination"] == dest
    assert patched["writerIdentity"] == created["writerIdentity"]
    assert sinks.get(sinkName=name).execute()["filter"] == "severity>=WARNING"

    both = sinks.patch(sinkName=name, updateMask="description,disabled", body={"description": "d", "disabled": True}).execute()
    assert both["description"] == "d" and both["disabled"] is True and both["filter"] == "severity>=WARNING"

    unmasked = sinks.patch(sinkName=name, body={"description": "e"}).execute()
    assert unmasked["description"] == "e" and unmasked["destination"] == dest

    assert status(sinks.patch(sinkName=f"{parent}/sinks/missing", updateMask="filter", body={"filter": "x"})) == 404
