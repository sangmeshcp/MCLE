# verifies(L2): gcp/bigquery: datasets.insert, datasets.get, datasets.list, datasets.patch, datasets.update, datasets.delete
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
    return bigquery.Client(project=project, credentials=AnonymousCredentials(), client_options={"api_endpoint": mcle})


@pytest.fixture
def rest(mcle):
    doc = (SPECS / "bigquery.v2.json").read_text()
    return build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": mcle + "/bigquery/v2/"}).datasets()


def test_dataset_lifecycle(bq, project):
    ds = bigquery.Dataset(f"{project}.sales")
    ds.description = "first"
    ds.labels = {"env": "dev"}
    created = bq.create_dataset(ds)
    assert created.dataset_id == "sales" and created.project == project
    assert created.full_dataset_id == f"{project}:sales"
    assert created.location == "US" and created.etag and created.created and created.modified
    assert created.labels == {"env": "dev"} and created.description == "first"
    assert created.access_entries

    got = bq.get_dataset(f"{project}.sales")
    assert got.etag == created.etag and got.description == "first"

    got.description = "second"
    got.labels = {"env": "prod", "team": "x"}
    patched = bq.update_dataset(got, ["description", "labels"])
    assert patched.description == "second" and patched.labels == {"env": "prod", "team": "x"}
    assert patched.etag != created.etag and patched.location == "US"
    assert bq.get_dataset(f"{project}.sales").description == "second"

    bq.create_dataset(bigquery.Dataset(f"{project}.ops"), exists_ok=False)
    assert sorted(d.dataset_id for d in bq.list_datasets()) == ["ops", "sales"]

    bq.delete_dataset(f"{project}.ops")
    assert [d.dataset_id for d in bq.list_datasets()] == ["sales"]
    with pytest.raises(NotFound):
        bq.get_dataset(f"{project}.ops")


def test_dataset_location_and_projects_isolated(mcle, bq, project):
    ds = bigquery.Dataset(f"{project}.eu")
    ds.location = "EU"
    assert bq.create_dataset(ds).location == "EU"
    other = bigquery.Client(project="other-" + project, credentials=AnonymousCredentials(), client_options={"api_endpoint": mcle})
    assert list(other.list_datasets()) == []


def test_dataset_errors(bq, project):
    bq.create_dataset(bigquery.Dataset(f"{project}.dup"))
    with pytest.raises(Conflict):
        bq.create_dataset(bigquery.Dataset(f"{project}.dup"))
    assert bq.create_dataset(bigquery.Dataset(f"{project}.dup"), exists_ok=True).dataset_id == "dup"
    with pytest.raises(NotFound):
        bq.get_dataset(f"{project}.missing")
    with pytest.raises(NotFound):
        bq.delete_dataset(f"{project}.missing")
    bq.delete_dataset(f"{project}.missing", not_found_ok=True)
    with pytest.raises(NotFound):
        ghost = bigquery.Dataset(f"{project}.missing")
        ghost.description = "x"
        bq.update_dataset(ghost, ["description"])
    for bad in ("bad-name", "has space", "dot.ted"):
        with pytest.raises(BadRequest):
            bq._call_api(None, method="POST", path=f"/projects/{project}/datasets",
                         data={"datasetReference": {"projectId": project, "datasetId": bad}})
    with pytest.raises(BadRequest):
        bq._call_api(None, method="POST", path=f"/projects/{project}/datasets", data={})


def test_dataset_delete_contents(bq, project):
    bq.create_dataset(bigquery.Dataset(f"{project}.full"))
    bq.create_table(bigquery.Table(f"{project}.full.t1"))
    with pytest.raises(BadRequest) as e:
        bq.delete_dataset(f"{project}.full")
    assert "still in use" in str(e.value)
    assert bq.get_table(f"{project}.full.t1")
    bq.delete_dataset(f"{project}.full", delete_contents=True)
    with pytest.raises(NotFound):
        bq.get_dataset(f"{project}.full")
    bq.create_dataset(bigquery.Dataset(f"{project}.full"))
    assert list(bq.list_tables(f"{project}.full")) == []


def test_dataset_update_replaces(rest, bq, project):
    ds = bigquery.Dataset(f"{project}.rep")
    ds.labels = {"a": "1"}
    ds.description = "keep?"
    created = bq.create_dataset(ds)
    out = rest.update(projectId=project, datasetId="rep", body={
        "datasetReference": {"projectId": project, "datasetId": "rep"}, "labels": {"b": "2"}}).execute()
    assert out["labels"] == {"b": "2"} and "description" not in out
    assert out["etag"] != created.etag and out["location"] == "US"
    assert out["access"]
    with pytest.raises(HttpError) as e:
        rest.update(projectId=project, datasetId="nope", body={}).execute()
    assert e.value.resp.status == 404


def test_dataset_patch_null_clears(rest, bq, project):
    ds = bigquery.Dataset(f"{project}.clr")
    ds.description = "x"
    bq.create_dataset(ds)
    out = rest.patch(projectId=project, datasetId="clr", body={"description": None}).execute()
    assert "description" not in out
    ro = rest.patch(projectId=project, datasetId="clr", body={"location": "EU", "id": "zzz"}).execute()
    assert ro["location"] == "US" and ro["id"] == f"{project}:clr"
