# verifies(L2): gcp/eventarc: projects.locations.triggers.create, projects.locations.triggers.get
# verifies(L1): gcp/iam: projects.serviceAccounts.actAs
# verifies(L2): gcp/eventarc: projects.locations.triggers.list, projects.locations.triggers.patch, projects.locations.triggers.delete
"""Eventarc through the discovery client built from the vendored eventarc/v1 document."""
import base64
import contextlib
import io
import json
import pathlib
import threading
import time
import uuid
import zipfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import httplib2
import pytest
import requests
from conftest import start
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import functions_v2, pubsub_v1, storage
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

started = contextlib.contextmanager(start)
SPECS = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api"

CODE = """
import json, os, urllib.request
import functions_framework

@functions_framework.http
def receive(request):
    seen = {"path": request.path, "headers": {k.lower(): v for k, v in request.headers.items()},
            "data": request.get_json(silent=True)}
    urllib.request.urlopen(urllib.request.Request(os.environ["SINK"], data=json.dumps(seen).encode())).read()
    return "ok"

@functions_framework.cloud_event
def on_event(event):
    seen = {"type": event["type"], "data": event.data}
    urllib.request.urlopen(urllib.request.Request(os.environ["SINK"], data=json.dumps(seen).encode())).read()
"""


@pytest.fixture
def sink():
    seen = []

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self):
            seen.append(json.loads(self.rfile.read(int(self.headers["content-length"]))))
            self.send_response(200)
            self.end_headers()

        def log_message(self, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    yield f"http://127.0.0.1:{server.server_address[1]}/", seen
    server.shutdown()


class Env:
    def __init__(self, url, sink):
        self.url, (self.sink, self.seen) = url, sink
        self.project = f"p{uuid.uuid4().hex[:8]}"
        self.parent = f"projects/{self.project}/locations/us-central1"
        doc = (SPECS / "eventarc.v1.json").read_text()
        service = build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": url + "/"})
        self.triggers = service.projects().locations().triggers()

    def options(self):
        return dict(transport="rest", credentials=AnonymousCredentials(),
                    client_options=ClientOptions(api_endpoint=self.url))

    def account(self, name="run", headers=None):
        r = requests.post(f"{self.url}/v1/projects/{self.project}/serviceAccounts", json={"accountId": name},
                          headers=headers or {})
        assert r.ok or r.status_code == 409, r.text
        return f"{name}@{self.project}.iam.gserviceaccount.com"

    def function(self, name, entry="receive", **extra):
        client = functions_v2.FunctionServiceClient(**self.options())
        up = client.generate_upload_url(request={"parent": self.parent})
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w") as z:
            z.writestr("main.py", CODE)
        requests.put(up.upload_url, data=buf.getvalue(), headers={"content-type": "application/zip"})
        client.create_function(parent=self.parent, function_id=name, function={
            "build_config": {"runtime": "python312", "entry_point": entry,
                             "source": {"storage_source": up.storage_source}},
            "service_config": {"environment_variables": {"SINK": self.sink}}, **extra}).result()

    def trigger(self, name, filters, account=None, destination=None, **body):
        body = {"eventFilters": [{"attribute": k, "value": v} for k, v in filters.items()],
                "serviceAccount": account or self.account("runner"),
                "destination": destination or {"cloudRun": {"service": "receiver", "region": "us-central1"}}, **body}
        return self.triggers.create(parent=self.parent, triggerId=name, body=body).execute()

    def received(self, count=1, seconds=30):
        deadline = time.time() + seconds
        while len(self.seen) < count:
            assert time.time() < deadline, self.seen
            time.sleep(0.05)
        return self.seen


def status(call):
    with pytest.raises(HttpError) as e:
        call()
    return e.value.resp.status


PUBLISHED = {"type": "google.cloud.pubsub.topic.v1.messagePublished"}


def test_pubsub_trigger(mcle, sink):
    env = Env(mcle, sink)
    env.function("receiver")
    env.trigger("t", PUBLISHED, destination={"cloudRun": {"service": "receiver", "region": "us-central1",
                                                          "path": "/events"}})
    name = f"{env.parent}/triggers/t"
    got = env.triggers.get(name=name).execute()
    topic = got["transport"]["pubsub"]["topic"]
    assert topic.startswith(f"projects/{env.project}/topics/eventarc-us-central1-t-") and got["uid"]
    pub = pubsub_v1.PublisherClient(credentials=AnonymousCredentials(), client_options={"api_endpoint": mcle},
                                    transport="rest")
    pub.publish(topic, b"hello", k="v").result()
    [event] = env.received()
    assert event["path"] == "/events"
    assert event["headers"]["ce-type"] == PUBLISHED["type"]
    assert event["headers"]["ce-source"] == f"//pubsub.googleapis.com/{topic}"
    assert event["data"]["message"]["data"] == "aGVsbG8=" and event["data"]["message"]["attributes"] == {"k": "v"}
    assert event["data"]["subscription"] == got["transport"]["pubsub"]["subscription"]

    assert [t["name"] for t in env.triggers.list(parent=env.parent).execute()["triggers"]] == [name]
    env.triggers.patch(name=name, updateMask="labels", body={"labels": {"a": "b"}}).execute()
    assert env.triggers.get(name=name).execute()["labels"] == {"a": "b"}
    env.triggers.delete(name=name).execute()
    assert status(lambda: env.triggers.get(name=name).execute()) == 404
    assert topic not in [t.name for t in pub.list_topics(project=f"projects/{env.project}")]


def test_storage_triggers_reach_an_event_function(mcle, sink):
    env = Env(mcle, sink)
    gcs = storage.Client(project=env.project, credentials=AnonymousCredentials(),
                         client_options={"api_endpoint": mcle})
    bucket = gcs.create_bucket(f"ev-{uuid.uuid4().hex[:8]}")
    topic = f"projects/{env.project}/topics/unused"
    pubsub_v1.PublisherClient(credentials=AnonymousCredentials(), client_options={"api_endpoint": mcle},
                              transport="rest").create_topic(name=topic)
    env.function("receiver", "on_event", event_trigger={
        "pubsub_topic": topic, "event_type": PUBLISHED["type"]})
    env.trigger("made", {"type": "google.cloud.storage.object.v1.finalized", "bucket": bucket.name})
    env.trigger("gone", {"type": "google.cloud.storage.object.v1.deleted", "bucket": bucket.name})
    bucket.blob("a/b.txt").upload_from_string("x")
    [made] = env.received()
    assert made["type"].endswith("finalized") and made["data"]["name"] == "a/b.txt"
    bucket.blob("a/b.txt").delete()
    assert env.received(2)[1]["type"].endswith("deleted")


def test_unsupported_triggers_are_rejected(mcle, sink):
    env = Env(mcle, sink)
    env.function("receiver")
    finalized = {"type": "google.cloud.storage.object.v1.finalized"}
    for filters, extra in [
        ({"type": "google.cloud.firestore.document.v1.written", "database": "(default)"}, {}),
        ({"type": "google.cloud.audit.log.v1.written"}, {}),
        (finalized, {}),
        (PUBLISHED, {"destination": {"gke": {"cluster": "c"}}}),
        (PUBLISHED, {"destination": {"cloudRun": {"service": "container", "region": "us-central1"}}}),
        (PUBLISHED, {"eventDataContentType": "application/protobuf"}),
        (PUBLISHED, {"channel": "c"}),
    ]:
        assert status(lambda: env.trigger("t", filters, **extra)) == 400


def test_iam_enforce(sink):
    with started({"MCLE_IAM": "enforce"}) as url:
        env = Env(url, sink)
        who = base64.urlsafe_b64encode(b'{"email":"admin@example.com"}').decode().rstrip("=")
        admin = {"authorization": f"Bearer e30.{who}."}

        def token(email):
            claims = {"iss": email, "scope": "https://www.googleapis.com/auth/cloud-platform", "aud": f"{url}/token"}
            assertion = "e30." + base64.urlsafe_b64encode(json.dumps(claims).encode()).rstrip(b"=").decode() + ".sig"
            r = requests.post(f"{url}/token", data={
                "grant_type": "urn:ietf:params:oauth:grant-type:jwt-bearer", "assertion": assertion})
            return r.json()["access_token"]

        def bind(bindings):
            bindings = [{"role": "roles/owner", "members": ["serviceAccount:admin@example.com"]}, *bindings]
            r = requests.post(f"{url}/v1/projects/{env.project}:setIamPolicy", headers=admin,
                              json={"policy": {"bindings": bindings}})
            assert r.ok, r.text

        env.function("receiver")
        deployer, invoker, idle = (env.account(n, admin) for n in ("deployer", "invoker", "idlerun"))
        topic = f"projects/{env.project}/topics/in"
        assert requests.put(f"{url}/v1/{topic}", headers=admin).ok
        transport = {"pubsub": {"topic": topic}}
        r = requests.post(f"{url}/v1/projects/{env.project}/roles", headers={**admin, "x-goog-api-client": "test"},
                          json={"roleId": "deploy", "role": {"includedPermissions": ["eventarc.triggers.create"]}})
        assert r.ok, r.text
        owner = [
            {"role": r.json()["name"], "members": [f"serviceAccount:{deployer}"]},
            {"role": "roles/run.invoker", "members": [f"serviceAccount:{invoker}"]},
        ]
        bind(owner)
        headers = {"authorization": f"Bearer {token(deployer)}"}
        stranger = {"authorization": f"Bearer {token(idle)}"}
        body = {"eventFilters": [{"attribute": "type", "value": PUBLISHED["type"]}], "transport": transport,
                "serviceAccount": invoker,
                "destination": {"cloudRun": {"service": "receiver", "region": "us-central1"}}}

        def create(name, **changes):
            return requests.post(f"{url}/v1/{env.parent}/triggers?triggerId={name}", headers=headers,
                                 json={**body, **changes})

        refused = requests.get(f"{url}/v1/{env.parent}/triggers", headers=stranger)
        assert refused.status_code == 403, refused.text
        r = create("t")
        assert r.status_code == 403 and "actAs" in r.text, r.text
        bind(owner + [{"role": "roles/iam.serviceAccountUser", "members": [f"serviceAccount:{deployer}"]}])
        r = create("t")
        assert r.ok, r.text
        assert create("u", serviceAccount=idle).ok
        bind(owner)
        r = create("v")
        assert r.status_code == 403 and "actAs" in r.text, r.text

        r = requests.post(f"{url}/v1/{topic}:publish", headers=admin, json={"messages": [{"data": "aGk="}]})
        assert r.ok, r.text
        env.received()
        time.sleep(1)
        # The account without run.invoker delivered nothing.
        assert len(env.seen) == 1


@pytest.mark.parametrize("env", [{}, {"MCLE_IAM": "enforce"}])
def test_the_account_judged_is_the_one_the_trigger_runs_as(sink, env):
    """A trigger takes the email of an existing service account and nothing that could be read as
    another."""
    with started(env) as url:
        e = Env(url, sink)
        who = base64.urlsafe_b64encode(b'{"email":"admin@example.com"}').decode().rstrip("=")
        admin = {"authorization": f"Bearer e30.{who}."} if env else {}
        e.function("receiver")
        email = e.account("runner", admin)
        unique = requests.get(f"{url}/v1/projects/{e.project}/serviceAccounts/{email}",
                              headers=admin).json()["uniqueId"]
        topic = f"projects/{e.project}/topics/in"
        assert requests.put(f"{url}/v1/{topic}", headers=admin).ok
        body = {"eventFilters": [{"attribute": "type", "value": PUBLISHED["type"]}],
                "transport": {"pubsub": {"topic": topic}}, "serviceAccount": email,
                "destination": {"cloudRun": {"service": "receiver", "region": "us-central1"}}}
        triggers = f"{url}/v1/{e.parent}/triggers"
        taken = []
        for n, account in enumerate([
            f"projects/{e.project}/serviceAccounts/{email}",
            f"projects/another/serviceAccounts/{email}",
            f"projects/-/serviceAccounts/{email}",
            f"projects/another/serviceAccounts/x/{email}",
            f"other@{e.project}.iam.gserviceaccount.com/{email}",
            f"{email}/", f"/{email}", f"-/{email}",
            unique,
            f"nobody@{e.project}.iam.gserviceaccount.com",
            "nobody@another.iam.gserviceaccount.com",
        ]):
            r = requests.post(f"{triggers}?triggerId=t{n}", headers=admin, json={**body, "serviceAccount": account})
            if r.status_code not in (400, 403, 404):
                taken.append((account, r.status_code))
        assert taken == []
        r = requests.post(f"{triggers}?triggerId=good", headers=admin, json=body)
        assert r.ok, r.text
        r = requests.patch(f"{url}/v1/{e.parent}/triggers/good?updateMask=serviceAccount", headers=admin,
                           json={"serviceAccount": unique})
        assert r.status_code == 400, r.text
