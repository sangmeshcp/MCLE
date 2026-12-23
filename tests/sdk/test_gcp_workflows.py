# verifies(L2): gcp/workflows: projects.locations.workflows.create, projects.locations.workflows.get, projects.locations.workflows.list
# verifies(L2): gcp/workflows: projects.locations.workflows.patch, projects.locations.workflows.delete
# verifies(L2): gcp/workflowexecutions: projects.locations.workflows.executions.create, projects.locations.workflows.executions.get
# verifies(L2): gcp/workflowexecutions: projects.locations.workflows.executions.list, projects.locations.workflows.executions.cancel
import json
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest
import requests
from conftest import start
from google.api_core.client_options import ClientOptions
from google.api_core.exceptions import BadRequest, Conflict, NotFound
from google.auth.credentials import AnonymousCredentials
from google.cloud import pubsub_v1, resourcemanager_v3, workflows_v1
from google.iam.v1 import policy_pb2
from google.protobuf import field_mask_pb2



def opts(url):
    return dict(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=url))


class Executions:
    """The Executions REST API: google-cloud-workflows ships only a gRPC client for it."""

    def __init__(self, url):
        self.url = url

    def call(self, method, path, **kw):
        r = requests.request(method, f"{self.url}/v1/{path}", **kw)
        if r.status_code == 404:
            raise NotFound(r.text)
        assert r.ok, r.text
        return r.json()

    def create(self, parent, body):
        return self.call("POST", f"{parent}/executions", json=body)

    def get(self, name):
        return self.call("GET", name)

    def cancel(self, name):
        return self.call("POST", f"{name}:cancel", json={})

    def list(self, parent, **params):
        return self.call("GET", f"{parent}/executions", params=params)


class Env:
    def __init__(self, url):
        self.url = url
        self.project = f"p{uuid.uuid4().hex[:8]}"
        self.parent = f"projects/{self.project}/locations/us-central1"
        self.workflows = workflows_v1.WorkflowsClient(**opts(url))
        self.executions = Executions(url)

    def deploy(self, source, **fields):
        wid = f"w{uuid.uuid4().hex[:8]}"
        source = source if isinstance(source, str) else json.dumps(source)
        return self.workflows.create_workflow(parent=self.parent, workflow_id=wid,
                                              workflow={"source_contents": source, **fields}).result()

    def start(self, workflow, argument=None):
        body = {} if argument is None else {"argument": json.dumps(argument)}
        return self.executions.create(workflow.name, body)

    def finish(self, execution, timeout=20):
        deadline = time.time() + timeout
        while True:
            x = self.executions.get(execution["name"])
            if x["state"] != "ACTIVE":
                return x
            assert time.time() < deadline, "execution did not finish"
            time.sleep(0.02)

    def run(self, source, argument=None, **fields):
        return self.finish(self.start(self.deploy(source, **fields), argument))

    def result(self, source, argument=None, **fields):
        x = self.run(source, argument, **fields)
        assert x["state"] == "SUCCEEDED", x["error"]["payload"]
        return json.loads(x["result"])


@pytest.fixture
def env(mcle):
    return Env(mcle)


def test_definitions_and_revisions(env):
    source = "- done:\n    return: 1\n"
    w = env.deploy(source, description="d", labels={"env": "test"}, user_env_vars={"A": "1"})
    assert w.state == workflows_v1.Workflow.State.ACTIVE and w.revision_id.startswith("000001-")
    assert w.service_account.endswith(f"default@{env.project}.iam.gserviceaccount.com")
    wid = w.name.rsplit("/", 1)[1]
    with pytest.raises(Conflict):
        env.workflows.create_workflow(parent=env.parent, workflow_id=wid, workflow={"source_contents": source}).result()
    assert env.workflows.get_workflow(name=w.name).source_contents == source
    assert [i.name for i in env.workflows.list_workflows(parent=env.parent)] == [w.name]
    same = env.workflows.update_workflow(workflow={"name": w.name, "description": "e"},
                                         update_mask=field_mask_pb2.FieldMask(paths=["description"])).result()
    assert same.revision_id == w.revision_id and same.description == "e"
    changed = env.workflows.update_workflow(workflow={"name": w.name, "source_contents": "- done:\n    return: 2\n"},
                                            update_mask=field_mask_pb2.FieldMask(paths=["source_contents"])).result()
    assert changed.revision_id.startswith("000002-")
    x = env.finish(env.start(changed))
    assert x["result"] == "2" and x["workflowRevisionId"] == changed.revision_id
    env.workflows.delete_workflow(name=w.name).result()
    with pytest.raises(NotFound):
        env.workflows.get_workflow(name=w.name)
    with pytest.raises(NotFound):
        env.start(w)


@pytest.mark.parametrize("source,message", [
    ("- a:\n    call: googleapis.bigquery.v2.jobs.query\n", "connector"),
    ("- a:\n    call: http.get\n    args:\n      url: https://example.com/\n", "not reachable"),
    ("- a:\n    call: events.await_callback\n", "not supported"),
    ("- a:\n    next: nowhere\n", "no step"),
    ("- a:\n    assign:\n      - x: ${nope(1)}\n", "not supported"),
    ("- a:\n    return: ${1 +}\n", "expression"),
    ("- a:\n    return: 1\n- a:\n    return: 2\n", "duplicate"),
    ("main:\n  steps:\n    - a:\n        call: sub\nsub:\n  params: [x]\n  steps:\n    - b:\n        return: ${x}\n", "needs the argument"),
    ("a: &x [1]\nmain: *x\n", "aliases"),
    ("- a:\n    bogus: 1\n", "exactly one"),
])
def test_invalid_sources_are_refused(env, source, message):
    with pytest.raises(BadRequest, match=message):
        env.deploy(source)


DATA = """
main:
  params: [args]
  steps:
    - init:
        assign:
          - total: 0
          - seen: []
          - config: {"a": {"b": [1, 2]}}
          - config.a.b[2]: ${args.n}
    - each:
        for:
          value: v
          index: i
          in: ${args.items}
          steps:
            - skip:
                switch:
                  - condition: ${v == "skip"}
                    next: continue
                  - condition: ${v == "stop"}
                    next: break
            - add:
                assign:
                  - total: ${total + len(v)}
                  - seen: ${list.concat(seen, text.to_upper(v) + "-" + string(i))}
    - counted:
        for:
          value: k
          range: [1, 4]
          steps:
            - add:
                assign:
                  - total: ${total + k * 100}
    - label:
        call: label_of
        args:
          n: ${total}
        result: label
    - done:
        return:
          total: ${total}
          seen: ${seen}
          label: ${label}
          b: ${config.a.b}
          math: ${[7 // -2, 7 % -2, 7 / 2, "b" in "abc", 2 in [1, 2], not (1 == 2) and true]}
          env: ${sys.get_env("GOOGLE_CLOUD_PROJECT_ID") + ":" + sys.get_env("A") + ":" + default(sys.get_env("B"), "none")}

label_of:
  params: [n, {suffix: "!"}]
  steps:
    - pick:
        switch:
          - condition: ${n > 1000}
            return: ${"big" + suffix}
    - small:
        return: small
"""


def test_data_flow_loops_and_subworkflows(env):
    out = env.result(DATA, {"items": ["ab", "skip", "cde", "stop", "never"], "n": 3}, user_env_vars={"A": "1"})
    assert out == {"total": 1005, "seen": ["AB-0", "CDE-2"], "label": "big!", "b": [1, 2, 3],
                   "math": [-4, -1, 3.5, True, True, True], "env": f"{env.project}:1:none"}


def test_switch_steps_next_and_end(env):
    source = """
- pick:
    switch:
      - condition: ${1 > 2}
        next: never
      - condition: true
        steps:
          - one:
              assign:
                - x: 1
          - two:
              assign:
                - x: ${x + 1}
- after:
    steps:
      - inner:
          assign:
            - x: ${x * 10}
    next: end
- never:
    return: never
"""
    assert env.result(source) is None
    assert env.result("- a:\n    assign:\n      - x: 5\n- b:\n    switch:\n      - condition: ${x == 5}\n        return: five\n- c:\n    return: other\n") == "five"


ERRORS = """
main:
  steps:
    - init:
        assign:
          - log: []
          - tries: 0
    - retried:
        try:
          steps:
            - count:
                assign:
                  - tries: ${tries + 1}
            - boom:
                raise:
                  code: 503
                  message: busy
        retry:
          predicate: ${transient}
          max_retries: 2
          backoff:
            initial_delay: 0.01
            max_delay: 0.02
            multiplier: 2
        except:
          as: e
          steps:
            - note:
                assign:
                  - log: ${list.concat(log, e.message)}
    - missing:
        try:
          assign:
            - y: ${nothing}
        except:
          as: e
          steps:
            - note:
                assign:
                  - log: ${list.concat(log, e.tags[0])}
    - zero:
        try:
          return: ${1 / 0}
        except:
          as: e
          steps:
            - note:
                assign:
                  - log: ${list.concat(log, e.tags[0])}
    - done:
        return:
          tries: ${tries}
          log: ${log}

transient:
  params: [e]
  steps:
    - check:
        switch:
          - condition: ${e.code == 503}
            return: true
    - no:
        return: false
"""


def test_errors_retries_and_uncaught(env):
    assert env.result(ERRORS) == {"tries": 3, "log": ["busy", "KeyError", "ZeroDivisionError"]}
    x = env.run("- a:\n    raise: broken\n")
    assert x["state"] == "FAILED" and json.loads(x["error"]["payload"]) == "broken"
    x = env.run('- a:\n    raise: {"code": 7, "message": "m"}\n')
    assert json.loads(x["error"]["payload"]) == {"code": 7, "message": "m"}
    x = env.run("- a:\n    assign:\n      - x: 1\n- b:\n    next: a\n")
    assert x["state"] == "FAILED" and "ResourceLimitError" in x["error"]["payload"]


def test_parallel(env):
    source = """
- init:
    assign:
      - total: 0
      - names: {}
- branches:
    parallel:
      shared: [names]
      branches:
        - first:
            steps:
              - a:
                  assign:
                    - names.a: 1
        - second:
            steps:
              - b:
                  assign:
                    - names.b: 2
- loop:
    parallel:
      shared: [total]
      concurrency_limit: 2
      for:
        value: v
        range: [1, 5]
        steps:
          - add:
              assign:
                - total: ${total + v}
- done:
    return:
      total: ${total}
      names: ${names}
"""
    assert env.result(source) == {"total": 15, "names": {"a": 1, "b": 2}}


def test_sleep_cancel_list_and_isolation(env):
    w = env.deploy("- wait:\n    call: sys.sleep\n    args:\n      seconds: 3600\n")
    x = env.start(w, {"a": 1})
    assert x["state"] == "ACTIVE" and json.loads(x["argument"]) == {"a": 1}
    other = env.start(w)
    assert env.executions.cancel(x["name"])["state"] == "CANCELLED"
    listed = env.executions.list(w.name)["executions"]
    assert {e["name"] for e in listed} == {x["name"], other["name"]} and all("argument" not in e for e in listed)
    first = env.executions.list(w.name, pageSize=1)
    assert len(env.executions.list(w.name, pageSize=1, pageToken=first["nextPageToken"])["executions"]) == 1
    env.executions.cancel(other["name"])
    with pytest.raises(NotFound):
        env.executions.get(w.name + "/executions/none")
    sid = f"wf{uuid.uuid4().hex[:8]}"
    requests.post(f"{env.url}/_mcle/sandboxes", json={"id": sid}).raise_for_status()
    assert requests.get(f"{env.url}/v1/{x['name']}", headers={"x-mcle-sandbox": sid}).status_code == 404


def test_connectors_http_and_loopback(env):
    publisher = pubsub_v1.PublisherClient(**opts(env.url))
    subscriber = pubsub_v1.SubscriberClient(**opts(env.url))
    topic = f"projects/{env.project}/topics/t"
    sub = f"projects/{env.project}/subscriptions/s"
    publisher.create_topic(name=topic)
    subscriber.create_subscription(name=sub, topic=topic)

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self):
            body = self.rfile.read(int(self.headers["content-length"]))
            code = 418 if self.path.startswith("/teapot") else 200
            self.send_response(code)
            self.send_header("content-type", "application/json")
            self.end_headers()
            self.wfile.write(json.dumps({"path": self.path, "got": json.loads(body)}).encode())

        def log_message(self, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    source = """
main:
  params: [args]
  steps:
    - init:
        assign:
          - refused: null
          - absent: null
          - tea: null
          - out: null
    - publish:
        call: googleapis.pubsub.v1.projects.topics.publish
        args:
          topic: ${args.topic}
          body:
            messages:
              - data: ${base64.encode("hello")}
        result: published
    - rest:
        call: http.get
        args:
          url: ${"https://pubsub.googleapis.com/v1/" + args.topic}
          auth:
            type: OAuth2
        result: got
    - anonymous:
        try:
          call: http.get
          args:
            url: ${"https://pubsub.googleapis.com/v1/" + args.topic}
        except:
          as: e
          steps:
            - keep:
                assign:
                  - refused: ${e.code}
    - missing:
        try:
          call: googleapis.pubsub.v1.projects.topics.publish
          args:
            topic: ${args.topic + "-none"}
            body: {messages: [{data: "eA=="}]}
        except:
          as: e
          steps:
            - keep:
                assign:
                  - absent: ${[e.code, e.body.error.status]}
    - local:
        call: http.post
        args:
          url: ${args.local + "/echo"}
          query: {q: "a b"}
          body: {n: 1}
        result: local
    - teapot:
        try:
          call: http.post
          args:
            url: ${args.local + "/teapot"}
            body: {}
        except:
          as: e
          steps:
            - keep:
                assign:
                  - tea: ${e.code}
    - outside:
        try:
          call: http.get
          args:
            url: ${"https://" + "example.com/"}
        except:
          as: e
          steps:
            - keep:
                assign:
                  - out: ${e.tags[0]}
    - done:
        return:
          ids: ${len(published.messageIds)}
          name: ${got.body.name}
          refused: ${refused}
          absent: ${absent}
          local: ${local.body}
          tea: ${tea}
          out: ${out}
"""
    out = env.result(source, {"topic": topic, "local": f"http://127.0.0.1:{server.server_address[1]}"})
    server.shutdown()
    assert out == {"ids": 1, "name": topic, "refused": 401, "absent": [404, "NOT_FOUND"],
                   "local": {"path": "/echo?q=a%20b", "got": {"n": 1}}, "tea": 418, "out": "ConnectionError"}
    pulled = subscriber.pull(subscription=sub, max_messages=10).received_messages
    assert [m.message.data for m in pulled] == [b"hello"]


def test_nesting_is_limited(env):
    with pytest.raises(BadRequest, match="longer than 400"):
        env.deploy("- a:\n    return: ${" + "not " * 30000 + "true}\n")
    for value in ("${[x]}", '{"a": "${x}"}'):
        x = env.run(f"- a:\n    assign:\n      - x: 1\n- b:\n    assign:\n      - x: {value}\n    next: b\n")
        assert x["state"] == "FAILED" and "ResourceLimitError" in x["error"]["payload"], x
    assert env.result("- a:\n    return: 1\n") == 1


@pytest.fixture(scope="module")
def clocked():
    yield from start({"MCLE_CLOCK": "fixed:2026-01-01T00:00:00Z", "MCLE_IAM": "enforce"})


def test_waits_iam_and_state(clocked):
    env = Env(clocked)
    account = f"runner@{env.project}.iam.gserviceaccount.com"
    topic = f"projects/{env.project}/topics/t"
    publisher = pubsub_v1.PublisherClient(**opts(env.url))
    publisher.create_topic(name=topic)
    source = f"""
- wait:
    call: sys.sleep
    args:
      seconds: 3600
- publish:
    call: googleapis.pubsub.v1.projects.topics.publish
    args:
      topic: {topic}
      body:
        messages: [{{data: "eA=="}}]
- done:
    return: sent
"""
    w = env.deploy(source, service_account=account)
    crm = resourcemanager_v3.ProjectsClient(**opts(env.url))

    # A project with a policy is enforced: anonymous callers may manage and run workflows, and
    # only the second account may publish.
    publishing = f"publisher@{env.project}.iam.gserviceaccount.com"
    allowed = env.deploy(source, service_account=publishing)
    policy = crm.get_iam_policy(request={"resource": f"projects/{env.project}"})
    for role, member in [("roles/workflows.admin", "allUsers"),
                         ("roles/pubsub.publisher", f"serviceAccount:{publishing}")]:
        policy.bindings.append(policy_pb2.Binding(role=role, members=[member]))
    crm.set_iam_policy(request={"resource": f"projects/{env.project}", "policy": policy})

    denied = env.start(w)
    time.sleep(0.2)
    assert env.executions.get(denied["name"])["state"] == "ACTIVE"
    requests.post(f"{env.url}/_mcle/clock/advance", json={"ms": 3_600_000}).raise_for_status()
    x = env.finish(denied)
    assert x["state"] == "FAILED" and x["duration"] == "3600.000s", x
    error = json.loads(x["error"]["payload"])
    assert error["code"] == 403 and error["body"]["error"]["status"] == "PERMISSION_DENIED"
    assert "pubsub.topics.publish" in error["body"]["error"]["message"]

    pending = env.start(allowed)
    state = requests.get(f"{env.url}/_mcle/state/export").content
    requests.post(f"{env.url}/_mcle/reset").raise_for_status()
    requests.post(f"{env.url}/_mcle/state/import", data=state).raise_for_status()
    requests.post(f"{env.url}/_mcle/clock/advance", json={"ms": 3_600_000}).raise_for_status()
    done = env.finish(pending)
    assert done.get("result") == '"sent"', done
    entries = requests.get(f"{env.url}/_mcle/requests").json()
    entries = entries if isinstance(entries, list) else entries.get("requests", [])
    assert any((e.get("via") or "").endswith(pending["name"].rsplit("/", 1)[1]) for e in entries)
