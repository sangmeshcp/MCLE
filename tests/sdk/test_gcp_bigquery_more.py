"""Table IAM, routines and finished jobs through google-cloud-bigquery."""
import json
import threading
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest
import requests
from google.api_core.exceptions import BadRequest, Conflict, Forbidden, NotFound
from google.auth.credentials import AnonymousCredentials
from google.cloud import bigquery

from conftest import start

# verifies(L2): gcp/bigquery: tables.getIamPolicy, tables.setIamPolicy, tables.testIamPermissions
# verifies(L2): gcp/bigquery: jobs.cancel, jobs.delete, projects.getServiceAccount
# verifies(L1): gcp/bigquery: routines.insert, routines.get, routines.list, routines.update, routines.delete

SQL = "x * 2"


@pytest.fixture
def project():
    return "p" + uuid.uuid4().hex[:8]


def client(url, project):
    return bigquery.Client(project=project, credentials=AnonymousCredentials(),
                           client_options={"api_endpoint": url})


class Engine(BaseHTTPRequestHandler):
    """Enough of an engine for a job to be recorded; MCLE keeps the job from then on."""

    def reply(self, body):
        data = json.dumps(body).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    jobs = {}

    def do_GET(self):
        self.reply(self.jobs.get(self.path.split("?")[0].rsplit("/", 1)[-1], {}))

    def do_POST(self):
        sent = json.loads(self.rfile.read(int(self.headers["content-length"])))
        job = {**sent, "kind": "bigquery#job", "status": {"state": "DONE"}}
        self.jobs[sent["jobReference"]["jobId"]] = job
        self.reply(job)

    def log_message(self, *args):
        pass


def routine(project, name="twice"):
    r = bigquery.Routine(f"{project}.shop.{name}")
    r.type_ = "SCALAR_FUNCTION"
    r.language = "SQL"
    r.body = SQL
    return r


def test_routines(mcle, project):
    bq = client(mcle, project)
    bq.create_dataset("shop")
    made = bq.create_routine(routine(project))
    assert made.body == SQL and made.created is not None
    with pytest.raises(Conflict):
        bq.create_routine(routine(project))
    with pytest.raises(BadRequest):
        empty = routine(project, "empty")
        empty.body = ""
        bq.create_routine(empty)
    made.description = "doubles"
    assert bq.update_routine(made, ["description", "type_", "body", "language"]).description \
        == "doubles"
    assert [r.routine_id for r in bq.list_routines("shop")] == ["twice"]
    with pytest.raises(BadRequest):
        bq.delete_dataset("shop")
    bq.delete_routine(made)
    with pytest.raises(NotFound):
        bq.get_routine(made)
    bq.create_routine(routine(project))
    bq.delete_dataset("shop", delete_contents=True)
    bq.create_dataset("shop")
    assert list(bq.list_routines("shop")) == []


def test_service_account(mcle, project):
    email = client(mcle, project).get_service_account_email()
    assert email.startswith("bq-") and email.endswith("@bigquery-encryption.iam.gserviceaccount.com")
    assert client(mcle, project).get_service_account_email() == email


def test_cancel_and_delete_a_finished_job(project):
    engine = ThreadingHTTPServer(("127.0.0.1", 0), Engine)
    threading.Thread(target=engine.serve_forever, daemon=True).start()
    server = start({"MCLE_EXTERNAL_BIGQUERY_URL":
                    f"http://127.0.0.1:{engine.server_address[1]}/{project}"})
    try:
        bq = client(next(server), project)
        job = bq.query("SELECT 1", job_id="one", retry=None, job_retry=None)
        cancelled = bq.cancel_job(job.job_id)
        assert cancelled.state == "DONE"
        assert bq.get_job(job.job_id).job_id == "one"
        bq.delete_job_metadata(job.job_id)
        for gone in (bq.get_job, bq.cancel_job, bq.delete_job_metadata):
            with pytest.raises(NotFound):
                gone("one", retry=None)
    finally:
        next(server, None)
        engine.shutdown()


@pytest.fixture(scope="module")
def enforced():
    yield from start({"MCLE_IAM": "enforce"})


def test_iam_enforce(enforced):
    project = "p" + uuid.uuid4().hex[:8]
    bq = client(enforced, project)
    bq.create_dataset("shop")
    people = bq.create_table(f"{project}.shop.people")
    bq.create_routine(routine(project))

    def grant(*roles):
        roles = ("roles/resourcemanager.projectIamAdmin",) + roles
        requests.post(f"{enforced}/v1/projects/{project}:setIamPolicy", timeout=10, json={
            "policy": {"bindings": [{"role": r, "members": ["allUsers"]} for r in roles]},
        }).raise_for_status()

    grant()
    for call in (
        lambda: bq.get_table(people, retry=None),
        lambda: bq.get_iam_policy(people, retry=None),
        lambda: bq.get_routine(f"{project}.shop.twice", retry=None),
        lambda: bq.delete_routine(f"{project}.shop.twice", retry=None),
        lambda: bq.cancel_job("one", retry=None),
        lambda: bq.delete_job_metadata("one", retry=None),
        lambda: bq.get_service_account_email(retry=None),
    ):
        with pytest.raises(Forbidden):
            call()

    grant("roles/bigquery.dataViewer")
    bq.get_routine(f"{project}.shop.twice")
    with pytest.raises(Forbidden):
        bq.delete_routine(f"{project}.shop.twice", retry=None)
    with pytest.raises(Forbidden):
        bq.set_iam_policy(people, bq.get_iam_policy(people), retry=None)

    grant("roles/bigquery.admin")
    policy = bq.get_iam_policy(people)
    policy.bindings = [{"role": "roles/bigquery.dataViewer", "members": {"allUsers"}}]
    assert bq.set_iam_policy(people, policy).bindings[0]["role"] == "roles/bigquery.dataViewer"
    assert bq.test_iam_permissions(people, ["bigquery.tables.get"]) == {
        "permissions": ["bigquery.tables.get"]}
    # The table's own policy still lets its reader in.
    grant()
    bq.get_table(people)
    with pytest.raises(Forbidden):
        bq.delete_table(people, retry=None)
