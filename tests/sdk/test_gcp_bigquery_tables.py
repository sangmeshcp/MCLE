# verifies(L2): gcp/bigquery: tables.insert, tables.get, tables.list, tables.patch, tables.update, tables.delete
import pathlib
import uuid

import httplib2
import pytest
from google.api_core.exceptions import BadRequest, Conflict, NotFound
from google.auth.credentials import AnonymousCredentials
from google.cloud import bigquery
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

SPECS = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api"


@pytest.fixture
def project():
    return "p" + uuid.uuid4().hex[:8]


@pytest.fixture
def bq(mcle, project):
    c = bigquery.Client(project=project, credentials=AnonymousCredentials(), client_options={"api_endpoint": mcle})
    c.create_dataset(bigquery.Dataset(f"{project}.d"))
    return c


@pytest.fixture
def rest(mcle):
    doc = (SPECS / "bigquery.v2.json").read_text()
    return build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": mcle + "/bigquery/v2/"}).tables()


SCHEMA = [
    bigquery.SchemaField("id", "INTEGER", mode="REQUIRED"),
    bigquery.SchemaField("name", "STRING"),
]


def test_table_lifecycle(bq, project):
    t = bigquery.Table(f"{project}.d.events", schema=SCHEMA)
    t.description = "events"
    t.labels = {"k": "v"}
    created = bq.create_table(t)
    assert created.table_id == "events" and created.dataset_id == "d" and created.project == project
    assert created.table_type == "TABLE" and created.location == "US"
    assert [f.name for f in created.schema] == ["id", "name"] and created.schema[0].mode == "REQUIRED"
    assert created.num_rows == 0 and created.num_bytes == 0 and created.etag and created.created
    assert created.labels == {"k": "v"}

    got = bq.get_table(f"{project}.d.events")
    assert got.etag == created.etag and got.description == "events"

    got.description = "changed"
    got.labels = {"k": "v2", "n": "1"}
    patched = bq.update_table(got, ["description", "labels"])
    assert patched.description == "changed" and patched.labels == {"k": "v2", "n": "1"}
    assert patched.etag != created.etag and [f.name for f in patched.schema] == ["id", "name"]

    bq.create_table(bigquery.Table(f"{project}.d.second"))
    assert sorted(x.table_id for x in bq.list_tables(f"{project}.d")) == ["events", "second"]

    bq.delete_table(f"{project}.d.second")
    assert [x.table_id for x in bq.list_tables(f"{project}.d")] == ["events"]
    with pytest.raises(NotFound):
        bq.get_table(f"{project}.d.second")


def test_schema_extension_via_patch(bq, project):
    bq.create_table(bigquery.Table(f"{project}.d.ev", schema=SCHEMA))
    t = bq.get_table(f"{project}.d.ev")
    t.schema = list(t.schema) + [bigquery.SchemaField("extra", "FLOAT")]
    out = bq.update_table(t, ["schema"])
    assert [f.name for f in out.schema] == ["id", "name", "extra"]


def test_view_table(bq, project):
    v = bigquery.Table(f"{project}.d.v")
    v.view_query = "SELECT 1 AS x"
    out = bq.create_table(v)
    assert out.table_type == "VIEW" and out.view_query == "SELECT 1 AS x"


def test_table_errors(bq, project):
    bq.create_table(bigquery.Table(f"{project}.d.dup"))
    with pytest.raises(Conflict):
        bq.create_table(bigquery.Table(f"{project}.d.dup"))
    assert bq.create_table(bigquery.Table(f"{project}.d.dup"), exists_ok=True).table_id == "dup"
    with pytest.raises(NotFound):
        bq.get_table(f"{project}.d.nope")
    with pytest.raises(NotFound):
        bq.delete_table(f"{project}.d.nope")
    bq.delete_table(f"{project}.d.nope", not_found_ok=True)
    with pytest.raises(NotFound):
        ghost = bigquery.Table(f"{project}.d.nope")
        ghost.description = "x"
        bq.update_table(ghost, ["description"])
    with pytest.raises(NotFound):
        bq.create_table(bigquery.Table(f"{project}.nodataset.t"))
    with pytest.raises(NotFound):
        list(bq.list_tables(f"{project}.nodataset"))
    with pytest.raises(NotFound):
        bq.get_table(f"{project}.nodataset.t")
    with pytest.raises(BadRequest):
        bq._call_api(None, method="POST", path=f"/projects/{project}/datasets/d/tables", data={})
    with pytest.raises(BadRequest):
        bq._call_api(None, method="POST", path=f"/projects/{project}/datasets/d/tables",
                     data={"tableReference": {"projectId": project, "datasetId": "d", "tableId": "bad/name"}})


def test_table_update_replaces(rest, bq, project):
    t = bigquery.Table(f"{project}.d.rep", schema=SCHEMA)
    t.description = "gone"
    t.labels = {"a": "1"}
    created = bq.create_table(t)
    out = rest.update(projectId=project, datasetId="d", tableId="rep", body={
        "tableReference": {"projectId": project, "datasetId": "d", "tableId": "rep"},
        "schema": {"fields": [{"name": "only", "type": "STRING"}]}, "labels": {"b": "2"}}).execute()
    assert [f["name"] for f in out["schema"]["fields"]] == ["only"] and out["labels"] == {"b": "2"}
    assert "description" not in out and out["etag"] != created.etag and out["numRows"] == "0"
    with pytest.raises(HttpError) as e:
        rest.update(projectId=project, datasetId="d", tableId="nope", body={}).execute()
    assert e.value.resp.status == 404


def test_tables_scoped_to_dataset(bq, project):
    bq.create_dataset(bigquery.Dataset(f"{project}.e"))
    bq.create_table(bigquery.Table(f"{project}.d.same"))
    bq.create_table(bigquery.Table(f"{project}.e.same"))
    bq.delete_table(f"{project}.d.same")
    assert bq.get_table(f"{project}.e.same").dataset_id == "e"
    assert list(bq.list_tables(f"{project}.d")) == []
