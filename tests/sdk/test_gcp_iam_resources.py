# A role granted on a resource works on that resource and not on its siblings, over REST and
# gRPC, and a role on its project works on both.
# verifies(L2): gcp/pubsub: projects.subscriptions.pull, projects.topics.publish, projects.topics.list
# verifies(L2): gcp/secretmanager: projects.secrets.versions.access, projects.secrets.list
# verifies(L2): gcp/storage: buckets.get, objects.get
# verifies(L2): gcp/cloudkms: projects.locations.keyRings.cryptoKeys.encrypt
# verifies(L2): gcp/cloudtasks: projects.locations.queues.tasks.create
# verifies(L2): gcp/cloudresourcemanager: projects.get
# verifies(L2): gcp/cloudfunctions: invoke.getRoot, projects.locations.functions.setIamPolicy
import base64
from contextlib import contextmanager

import grpc
import pytest
import requests
from google.api_core import exceptions as ex
from google.cloud import kms_v1, pubsub_v1, secretmanager
from google.cloud.kms_v1.services.key_management_service.transports import KeyManagementServiceGrpcTransport
from google.cloud.secretmanager_v1.services.secret_manager_service.transports import (
    SecretManagerServiceGrpcTransport)

from conftest import start

PROJECT = "res"
P = f"projects/{PROJECT}"
DATA = base64.b64encode(b"x").decode()
RING = f"{P}/locations/global/keyRings/r"
QUEUES = f"{P}/locations/us-central1/queues"


def ok(r):
    r.raise_for_status()
    return r.json()


def seed(url):
    """Two of everything, `a` and `b`."""
    for n in "ab":
        ok(requests.put(f"{url}/v1/{P}/topics/{n}", json={}))
        ok(requests.put(f"{url}/v1/{P}/subscriptions/{n}", json={"topic": f"{P}/topics/{n}"}))
        ok(requests.post(f"{url}/v1/{P}/secrets", params={"secretId": n}, json={"replication": {"automatic": {}}}))
        ok(requests.post(f"{url}/v1/{P}/secrets/{n}:addVersion", json={"payload": {"data": DATA}}))
        ok(requests.post(f"{url}/storage/v1/b", params={"project": PROJECT}, json={"name": f"res-{n}"}))
        ok(requests.post(f"{url}/upload/storage/v1/b/res-{n}/o", params={"uploadType": "media", "name": "d/o"},
                         data=b"x", headers={"content-type": "text/plain"}))
    ok(requests.post(f"{url}/v1/{P}/locations/global/keyRings", params={"keyRingId": "r"}, json={}))
    for n in "ab":
        ok(requests.post(f"{url}/v1/{RING}/cryptoKeys", params={"cryptoKeyId": n}, json={"purpose": "ENCRYPT_DECRYPT"}))
        ok(requests.post(f"{url}/v2/{QUEUES}", json={"name": f"{QUEUES}/{n}"}))


# kind -> (where the policy goes, role, call(url, n))
CASES = {
    "subscription": (lambda n: f"/v1/{P}/subscriptions/{n}", "roles/pubsub.subscriber",
                     lambda u, n: requests.post(f"{u}/v1/{P}/subscriptions/{n}:pull", json={"maxMessages": 1})),
    "topic": (lambda n: f"/v1/{P}/topics/{n}", "roles/pubsub.publisher",
              lambda u, n: requests.post(f"{u}/v1/{P}/topics/{n}:publish", json={"messages": [{"data": DATA}]})),
    "secret": (lambda n: f"/v1/{P}/secrets/{n}", "roles/secretmanager.secretAccessor",
               lambda u, n: requests.get(f"{u}/v1/{P}/secrets/{n}/versions/1:access")),
    "bucket": (lambda n: f"/storage/v1/b/res-{n}/iam", "roles/storage.objectViewer",
               lambda u, n: requests.get(f"{u}/storage/v1/b/res-{n}/o/d%2Fo", params={"alt": "media"})),
    "key": (lambda n: f"/v1/{RING}/cryptoKeys/{n}", "roles/cloudkms.cryptoKeyEncrypter",
            lambda u, n: requests.post(f"{u}/v1/{RING}/cryptoKeys/{n}:encrypt", json={"plaintext": DATA})),
    "queue": (lambda n: f"/v2/{QUEUES}/{n}", "roles/cloudtasks.enqueuer",
              lambda u, n: requests.post(f"{u}/v2/{QUEUES}/{n}/tasks", json={"task": {
                  "scheduleTime": "2030-01-01T00:00:00Z", "httpRequest": {"url": "http://127.0.0.1:1/"}}})),
}


@contextmanager
def enforced(path, role):
    server = start({"MCLE_IAM": "enforce"})
    url = next(server)
    try:
        seed(url)
        binding = {"role": role, "members": ["allUsers"]}
        if path.startswith("/storage/"):
            ok(requests.put(url + path, json={"bindings": [binding]}))
        else:
            ok(requests.post(f"{url}{path}:setIamPolicy", json={"policy": {"bindings": [binding]}}))
        yield url
    finally:
        next(server, None)


@pytest.mark.parametrize("kind", CASES)
def test_grant_on_a_resource(kind):
    where, role, call = CASES[kind]
    with enforced(where("a"), role) as url:
        r = call(url, "a")
        assert r.status_code == 200, r.text
        assert call(url, "b").status_code == 403


@pytest.mark.parametrize("kind", CASES)
def test_grant_on_the_project(kind):
    _, role, call = CASES[kind]
    with enforced(f"/v1/{P}", role) as url:
        for n in "ab":
            r = call(url, n)
            assert r.status_code == 200, r.text


@pytest.mark.parametrize("path, role, allowed, denied", [
    (f"/v1/{P}", "roles/pubsub.viewer", f"/v1/{P}/topics", "/v1/projects/other/topics"),
    (f"/v1/{P}", "roles/secretmanager.viewer", f"/v1/{P}/secrets", "/v1/projects/other/secrets"),
    (f"/v1/{P}", "roles/viewer", f"/v1/{P}", "/v1/projects/other"),
])
def test_collections_are_judged_by_their_parent(path, role, allowed, denied):
    with enforced(path, role) as url:
        r = requests.get(url + allowed)
        assert r.status_code == 200, r.text
        assert requests.get(url + denied).status_code == 403


def test_grpc_agrees_and_the_name_is_visible(monkeypatch):
    with enforced(f"/v1/{P}/subscriptions/a", "roles/pubsub.subscriber") as url:
        monkeypatch.setenv("PUBSUB_EMULATOR_HOST", url.split("://")[1])
        with pubsub_v1.SubscriberClient() as subscriber:
            subscriber.pull(request={"subscription": f"{P}/subscriptions/a", "max_messages": 1,
                                     "return_immediately": True})
            with pytest.raises(ex.PermissionDenied):
                subscriber.pull(subscription=f"{P}/subscriptions/b", max_messages=1)
        rows = requests.get(f"{url}/_mcle/requests", params={"service": "pubsub", "limit": 100}).json()
        assert f"{P}/subscriptions/b" in {r.get("resource") for r in rows}
    with enforced(f"/v1/{P}/secrets/a", "roles/secretmanager.secretAccessor") as url:
        secrets = secretmanager.SecretManagerServiceClient(transport=SecretManagerServiceGrpcTransport(
            channel=grpc.insecure_channel(url.split("://")[1])))
        assert secrets.access_secret_version(name=f"{P}/secrets/a/versions/1").payload.data == b"x"
        with pytest.raises(ex.PermissionDenied):
            secrets.access_secret_version(name=f"{P}/secrets/b/versions/1")
    with enforced(f"/v1/{RING}/cryptoKeys/a", "roles/cloudkms.cryptoKeyEncrypter") as url:
        kms = kms_v1.KeyManagementServiceClient(transport=KeyManagementServiceGrpcTransport(
            channel=grpc.insecure_channel(url.split("://")[1])))
        assert kms.encrypt(request={"name": f"{RING}/cryptoKeys/a", "plaintext": b"x"}).ciphertext
        with pytest.raises(ex.PermissionDenied):
            kms.encrypt(request={"name": f"{RING}/cryptoKeys/b", "plaintext": b"x"})


def test_conditions_and_deny_policies_see_the_full_name():
    binding = {"role": "roles/secretmanager.secretAccessor", "members": ["allUsers"], "condition": {
        "title": "one", "expression": f'resource.name.startsWith("{P}/secrets/a")'}}
    server = start({"MCLE_IAM": "enforce"})
    url = next(server)
    try:
        seed(url)
        ok(requests.post(f"{url}/v1/{P}:setIamPolicy", json={"policy": {"version": 3, "bindings": [binding]}}))
        access = lambda n: requests.get(f"{url}/v1/{P}/secrets/{n}/versions/1:access")
        assert access("a").status_code == 200
        denied = access("b")
        assert denied.status_code == 403
        explain = requests.get(f"{url}/_mcle/iam/explain",
                               params={"request_id": denied.headers["x-mcle-request-id"]}).json()
        assert explain["request"]["resource"] == f"{P}/secrets/b", explain
    finally:
        next(server, None)


def test_a_fault_can_name_the_resource(mcle):
    topic = "projects/res-faults/topics/t"
    ok(requests.put(f"{mcle}/v1/{topic}", json={}))
    rule = {"cloud": "gcp", "op": "projects.topics.publish", "resource": "projects/res-faults/*",
            "error": {"code": "UNAVAILABLE", "status": 503, "message": "x"}, "times": 1}
    ok(requests.post(f"{mcle}/_mcle/faults", json=rule))
    assert requests.post(f"{mcle}/v1/{topic}:publish", json={"messages": [{"data": DATA}]}).status_code == 503


def test_a_copy_needs_the_project_and_a_missing_bucket_is_still_not_found():
    with enforced("/storage/v1/b/res-a/iam", "roles/storage.objectAdmin") as url:
        copy = f"{url}/storage/v1/b/res-b/o/d%2Fo/copyTo/b/res-a/o/stolen"
        assert requests.post(copy).status_code == 403
    with enforced(f"/v1/{P}", "roles/storage.admin") as url:
        assert requests.get(f"{url}/storage/v1/b/no-such-bucket", params={"project": PROJECT}).status_code == 404


def test_invoking_one_function_does_not_open_its_sibling():
    server = start({"MCLE_IAM": "enforce"})
    url = next(server)
    try:
        parent = f"{P}/locations/us-central1"
        uris = {}
        for n in ("fa", "fb"):
            ok(requests.post(f"{url}/v2/{parent}/functions", params={"functionId": n}, json={
                "buildConfig": {"runtime": "python312", "entryPoint": "hello"}}))
            uris[n] = ok(requests.get(f"{url}/v2/{parent}/functions/{n}"))["serviceConfig"]["uri"]
        ok(requests.post(f"{url}/v2/{parent}/functions/fa:setIamPolicy", json={
            "policy": {"bindings": [{"role": "roles/run.invoker", "members": ["allUsers"]}]}}))
        invoke = lambda n: requests.get(url, headers={"Host": uris[n].removeprefix("https://")})
        assert invoke("fa").status_code != 403
        assert invoke("fb").status_code == 403
    finally:
        next(server, None)


def test_a_workflow_is_judged_by_its_own_name():
    wf = f"{P}/locations/us-central1/workflows"
    source = {"sourceContents": "main:\n  steps:\n    - done:\n        return: 1\n"}
    binding = {"members": ["allUsers"], "condition": {
        "title": "one", "expression": f"resource.name == '{wf}/a'"}}
    server = start({"MCLE_IAM": "enforce"})
    url = next(server)
    try:
        for n in "ab":
            ok(requests.post(f"{url}/v1/{wf}", params={"workflowId": n}, json=source))
        ok(requests.post(f"{url}/v1/{P}:setIamPolicy", json={"policy": {"version": 3, "bindings": [
            {**binding, "role": "roles/workflows.invoker"}]}}))
        token = {"Authorization": "Bearer someone"}
        for method, path in (("get", ""), ("post", "/executions")):
            call = lambda n: getattr(requests, method)(f"{url}/v1/{wf}/{n}{path}", headers=token,
                                                       **({"json": {}} if method == "post" else {}))
            assert call("a").status_code == 200, call("a").text
            assert call("b").status_code == 403, call("b").text
    finally:
        server.close()
