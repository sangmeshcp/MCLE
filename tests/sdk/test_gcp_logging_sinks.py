# verifies(L2): gcp/logging: projects.sinks.create, projects.sinks.get, projects.sinks.list, projects.sinks.update, projects.sinks.delete
# verifies(L1): gcp/logging: projects.sinks.patch
"""Sinks through google-cloud-logging's JSON API client; the Logging GAPIC client is gRPC-only."""
import uuid

import pytest
from google.api_core import exceptions as ex
from google.auth.credentials import AnonymousCredentials
from google.cloud import logging as gcl


@pytest.fixture
def client(mcle):
    project = "p" + uuid.uuid4().hex[:8]
    return gcl.Client(project=project, credentials=AnonymousCredentials(), _use_grpc=False,
                      client_options={"api_endpoint": mcle})


def test_sink_lifecycle(client):
    dest = "storage.googleapis.com/archive"
    sink = client.sink("errors", filter_="severity>=ERROR", destination=dest)
    assert not sink.exists()
    sink.create()
    assert sink.exists()

    got = client.sink("errors")
    got.reload()
    assert got.filter_ == "severity>=ERROR" and got.destination == dest
    assert got.writer_identity

    with pytest.raises(ex.Conflict):
        client.sink("errors", filter_="x", destination=dest).create()

    got.filter_ = "severity>=WARNING"
    got.update()
    again = client.sink("errors")
    again.reload()
    assert again.filter_ == "severity>=WARNING" and again.destination == dest

    masked = client.sink("errors", filter_="severity>=ERROR")
    masked._client._connection.api_request(
        "PUT", f"/projects/{client.project}/sinks/errors", query_params={"update_mask": "filter"},
        data={"name": "errors", "filter": "severity>=ERROR"})
    again.reload()
    assert again.filter_ == "severity>=ERROR" and again.destination == dest

    client.sink("audit", filter_="logName:audit", destination=dest).create()
    assert sorted(s.name for s in client.list_sinks()) == ["audit", "errors"]
    assert sorted(s.name for s in client.list_sinks(page_size=1)) == ["audit", "errors"]

    sink.delete()
    assert not sink.exists()
    assert [s.name for s in client.list_sinks()] == ["audit"]

    with pytest.raises(ex.NotFound):
        sink.delete()
    with pytest.raises(ex.NotFound):
        client.sink("errors").reload()
    with pytest.raises(ex.NotFound):
        client.sink("errors", filter_="x", destination=dest).update()


def test_sink_requires_destination(client):
    with pytest.raises(ex.BadRequest):
        client.sink("nodest", filter_="severity>=ERROR").create()
