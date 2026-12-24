"""BigQuery queries and rows through google-cloud-bigquery.

They run against goccy/bigquery-emulator: a binary named by MCLE_TEST_BQ_EMULATOR, or a
container when MCLE_TEST_SIDECARS names a container CLI.
"""
import os
import socket
import subprocess
import time
import uuid

import pytest
import requests
from google.api_core.exceptions import (BadRequest, Forbidden, GoogleAPICallError,
                                        MethodNotImplemented, NotFound)
from google.auth.credentials import AnonymousCredentials
from google.cloud import bigquery

from conftest import start

# verifies(L2): gcp/bigquery: jobs.query, jobs.insert, jobs.get, jobs.list, jobs.getQueryResults
# verifies(L2): gcp/bigquery: tabledata.insertAll, tabledata.list, jobs.queryWrite, jobs.queryRead

EMULATOR = os.environ.get("MCLE_TEST_BQ_EMULATOR")
SIDECARS = os.environ.get("MCLE_TEST_SIDECARS")
SCHEMA = [bigquery.SchemaField("id", "INTEGER"), bigquery.SchemaField("name", "STRING")]


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


@pytest.fixture
def project():
    return "p" + uuid.uuid4().hex[:8]


@pytest.fixture
def engine(project, tmp_path):
    """MCLE with a BigQuery engine that serves `project`."""
    if EMULATOR:
        port, grpc_port = free_port(), free_port()
        proc = subprocess.Popen([EMULATOR, f"--project={project}", "--host=127.0.0.1",
                                 f"--port={port}", f"--grpc-port={grpc_port}"], cwd=tmp_path)
        try:
            deadline = time.time() + 30
            while True:
                try:
                    socket.create_connection(("127.0.0.1", port), 1).close()
                    break
                except OSError:
                    assert time.time() < deadline, "bigquery-emulator did not start"
                    time.sleep(0.05)
            yield from start({"MCLE_EXTERNAL_BIGQUERY_URL": f"http://127.0.0.1:{port}"})
        finally:
            proc.kill()
            proc.wait()
    elif SIDECARS:
        yield from start({"MCLE_SIDECARS": SIDECARS})
    else:
        pytest.skip("set MCLE_TEST_BQ_EMULATOR or MCLE_TEST_SIDECARS to run query tests")


def client(url, project):
    return bigquery.Client(project=project, credentials=AnonymousCredentials(),
                           client_options={"api_endpoint": url})


def table(bq, name="people"):
    bq.create_dataset("shop", exists_ok=True)
    return bq.create_table(bigquery.Table(f"{bq.project}.shop.{name}", schema=SCHEMA))


def rows(job):
    return [tuple(r) for r in job.result(timeout=30)]


def test_queries_without_an_engine(mcle, project):
    bq = client(mcle, project)
    table(bq)
    with pytest.raises(MethodNotImplemented, match="--sidecars"):
        bq.query("SELECT 1", retry=None, job_retry=None).result()
    with pytest.raises(MethodNotImplemented, match="--sidecars"):
        bq.insert_rows_json("shop.people", [{"id": 1}], retry=None)


def test_rows_and_queries(engine, project):
    bq = client(engine, project)
    people = table(bq)
    assert bq.insert_rows_json(people, [{"id": 1, "name": "a"}, {"id": 2, "name": "b"}]) == []
    assert sorted(tuple(r) for r in bq.list_rows(people)) == [(1, "a"), (2, "b")]

    job = bq.query(f"SELECT id, name FROM `{project}.shop.people` ORDER BY id")
    assert rows(job) == [(1, "a"), (2, "b")]
    assert bq.get_job(job.job_id).state == "DONE"
    assert job.job_id in [j.job_id for j in bq.list_jobs()]
    assert rows(bq.query("SELECT sum(id) FROM shop.people")) == [(3,)]

    param = bigquery.QueryJobConfig(
        query_parameters=[bigquery.ScalarQueryParameter("n", "STRING", "b")])
    assert rows(bq.query("SELECT id FROM shop.people WHERE name = @n", job_config=param)) == [(2,)]
    assert [tuple(r) for r in bq.query_and_wait("SELECT count(*) FROM shop.people")] == [(2,)]
    rows(bq.query("UPDATE shop.people SET name = 'c' WHERE id = 2"))
    assert rows(bq.query("SELECT name FROM shop.people WHERE id = 2")) == [("c",)]

    with pytest.raises(BadRequest, match="nope"):
        bq.query("SELECT nope FROM shop.people").result(timeout=30)
    with pytest.raises(NotFound):
        bq.get_job("never-made")
    with pytest.raises((BadRequest, NotFound)):
        bq.query("SELECT * FROM shop.missing").result(timeout=30)

    # A deleted table takes its rows with it.
    bq.delete_table(people)
    with pytest.raises(GoogleAPICallError):
        rows(bq.query("SELECT * FROM shop.people"))
    people = table(bq)
    assert rows(bq.query("SELECT * FROM shop.people")) == []
    bq.delete_dataset("shop", delete_contents=True)
    with pytest.raises(GoogleAPICallError):
        rows(bq.query("SELECT * FROM shop.people"))


def test_a_reset_drops_rows(engine, project):
    bq = client(engine, project)
    people = table(bq)
    assert bq.insert_rows_json(people, [{"id": 1, "name": "a"}]) == []
    job = bq.query("SELECT 1")
    rows(job)
    requests.post(f"{engine}/_mcle/reset", timeout=10).raise_for_status()
    with pytest.raises(NotFound):
        bq.get_job(job.job_id)
    table(bq)
    assert rows(bq.query("SELECT * FROM shop.people")) == []


@pytest.mark.skipif(SIDECARS is not None and not EMULATOR,
                    reason="sidecars give each sandbox its own emulator")
def test_an_external_emulator_serves_one_sandbox(engine, project):
    bq = client(engine, project)
    table(bq)
    assert rows(bq.query("SELECT 1")) == [(1,)]
    requests.post(f"{engine}/_mcle/sandboxes", json={"id": "other"}, timeout=10).raise_for_status()
    r = requests.post(f"{engine}/bigquery/v2/projects/{project}/queries",
                      json={"query": "SELECT 1"}, headers={"x-mcle-sandbox": "other"}, timeout=30)
    assert r.status_code == 400 and "one project of one sandbox" in r.text


@pytest.fixture
def enforced(project):
    server = start({"MCLE_IAM": "enforce"})
    url = next(server)
    bq = client(url, project)
    table(bq, "open")
    table(bq, "closed")
    yield url
    next(server, None)


def grant(url, project, role, table=None):
    binding = {"role": role, "members": ["allUsers"]}
    if table:
        path = f"bigquery/v2/projects/{project}/datasets/shop/tables/{table}"
    else:
        path = f"v1/projects/{project}"
    requests.post(f"{url}/{path}:setIamPolicy", headers={"x-goog-api-client": "test"},
                  json={"policy": {"bindings": [binding]}}, timeout=10).raise_for_status()


def post(url, project, path, body):
    return requests.post(f"{url}/bigquery/v2/projects/{project}/{path}", json=body, timeout=10)


def test_iam_enforce_judges_queries_and_tables(enforced, project):
    url = enforced
    grant(url, project, "roles/bigquery.dataViewer", table="open")
    insert = {"rows": [{"json": {"id": 1}}]}
    # A viewer of one table may not write it, nor query the project.
    r = post(url, project, "datasets/shop/tables/open/insertAll", insert)
    assert r.status_code == 403 and "tables.updateData" in r.text, r.text
    assert post(url, project, "queries", {"query": "SELECT 1"}).status_code == 403
    listed = f"{url}/bigquery/v2/projects/{project}/datasets/shop/tables/"
    # Past IAM, a call without an engine says an engine is needed.
    assert requests.get(listed + "open/data", timeout=10).status_code == 501
    assert requests.get(listed + "closed/data", timeout=10).status_code == 403


def test_iam_a_statement_that_writes_needs_more(enforced, project):
    url = enforced
    grant(url, project, "roles/bigquery.jobUser")
    r = post(url, project, "queries", {"query": "SELECT 1"})
    assert r.status_code == 403 and "tables.getData" in r.text, r.text


def test_iam_a_reader_may_not_change_data(enforced, project):
    url = enforced
    attach = f"cloudresourcemanager.googleapis.com%2Fprojects%2F{project}"
    rule = {"denyRule": {"deniedPrincipals": ["principalSet://goog/public:all"],
                         "deniedPermissions": ["bigquery.googleapis.com/tables.updateData"]}}
    requests.post(f"{url}/v2/policies/{attach}/denypolicies", params={"policyId": "no-writes"},
                  json={"rules": [rule]}, headers={"x-goog-api-client": "test"},
                  timeout=10).raise_for_status()
    grant(url, project, "roles/bigquery.admin")
    assert post(url, project, "queries", {"query": "SELECT 1"}).status_code == 501
    for sql in ("DELETE FROM shop.open WHERE true", "/* SELECT */ DROP TABLE shop.open",
                "SELECT 1; DROP TABLE shop.open"):
        r = post(url, project, "queries", {"query": sql})
        assert r.status_code == 403, f"{sql}: {r.text}"
