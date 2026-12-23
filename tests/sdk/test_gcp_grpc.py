# The official clients' default gRPC transports (RFC 0008).
# verifies(L2): gcp/secretmanager: projects.secrets.create, projects.secrets.get, projects.secrets.list, projects.secrets.patch, projects.secrets.delete
# verifies(L2): gcp/secretmanager: projects.secrets.addVersion, projects.secrets.versions.access, projects.secrets.versions.get, projects.secrets.versions.list
# verifies(L2): gcp/secretmanager: projects.secrets.getIamPolicy, projects.secrets.setIamPolicy, projects.secrets.testIamPermissions
import subprocess
import sys

import grpc
import pytest
import requests
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import secretmanager
from google.cloud.secretmanager_v1.services.secret_manager_service.transports import SecretManagerServiceGrpcTransport
from google.iam.v1 import policy_pb2
from google.protobuf import field_mask_pb2

from conftest import _binary, start

P = "projects/grpc"
AUTOMATIC = {"replication": {"automatic": {}}}


def hostport(url):
    return url.split("://")[1]


def secrets(url, channel=None, metadata=()):
    channel = channel or grpc.insecure_channel(hostport(url))
    return secretmanager.SecretManagerServiceClient(transport=SecretManagerServiceGrpcTransport(channel=channel))


def rest_secrets(url):
    return secretmanager.SecretManagerServiceClient(
        transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=url))


def test_secret_manager_over_grpc_shares_state_with_rest(mcle):
    c, rest = secrets(mcle), rest_secrets(mcle)
    s = c.create_secret(request={"parent": P, "secret_id": "db", "secret": {**AUTOMATIC, "labels": {"a": "b"}}})
    assert s.name == f"{P}/secrets/db" and s.create_time and s.labels["a"] == "b"
    with pytest.raises(ex.AlreadyExists):
        c.create_secret(request={"parent": P, "secret_id": "db", "secret": AUTOMATIC})

    v = c.add_secret_version(parent=s.name, payload={"data": b"\x00over grpc"})
    assert v.name == f"{s.name}/versions/1" and v.state == secretmanager.SecretVersion.State.ENABLED
    assert rest.access_secret_version(name=f"{s.name}/versions/latest").payload.data == b"\x00over grpc"
    rest.add_secret_version(parent=s.name, payload={"data": b"over rest"})
    assert c.access_secret_version(name=f"{s.name}/versions/latest").payload.data == b"over rest"
    assert c.get_secret_version(name=v.name).name == v.name
    assert [x.name for x in c.list_secret_versions(parent=s.name)] == [f"{s.name}/versions/2", v.name]

    updated = c.update_secret(secret={"name": s.name, "labels": {"c": "d"}},
                              update_mask=field_mask_pb2.FieldMask(paths=["labels"]))
    assert dict(updated.labels) == {"c": "d"} and dict(c.get_secret(name=s.name).labels) == {"c": "d"}
    c.create_secret(parent=P, secret_id="two", secret=AUTOMATIC)
    pages = c.list_secrets(request={"parent": P, "page_size": 1})
    assert [x.name for x in pages] == [s.name, f"{P}/secrets/two"]

    policy = c.get_iam_policy(request={"resource": s.name})
    policy.bindings.append(policy_pb2.Binding(role="roles/secretmanager.viewer", members=["user:a@example.com"]))
    c.set_iam_policy(request={"resource": s.name, "policy": policy})
    assert c.get_iam_policy(request={"resource": s.name}).bindings[0].role == "roles/secretmanager.viewer"
    c.test_iam_permissions(request={"resource": s.name, "permissions": ["secretmanager.secrets.get"]})

    c.delete_secret(name=s.name)
    with pytest.raises(ex.NotFound) as e:
        c.get_secret(name=s.name)
    assert s.name in e.value.message

    last = requests.get(f"{mcle}/_mcle/requests", params={"service": "secretmanager", "limit": 2}).json()
    assert [r["op"] for r in last] == ["projects.secrets.delete", "projects.secrets.get"]


def test_tls_and_compression(mcle_https):
    url, bundle = mcle_https
    with open(bundle, "rb") as f:
        creds = grpc.ssl_channel_credentials(f.read())
    channel = grpc.secure_channel(hostport(url), creds, compression=grpc.Compression.Gzip)
    c = secrets(url, channel)
    s = c.create_secret(parent="projects/tls", secret_id="s", secret=AUTOMATIC)
    c.add_secret_version(parent=s.name, payload={"data": b"x" * 60000})
    assert c.access_secret_version(name=f"{s.name}/versions/1").payload.data == b"x" * 60000


def test_sandbox_metadata_faults_and_deadline(sandbox):
    url, sb = sandbox
    meta = [("x-mcle-sandbox", sb["id"])]
    c = secrets(url)
    c.create_secret(parent=P, secret_id="boxed", secret=AUTOMATIC, metadata=meta)
    with pytest.raises(ex.NotFound):
        c.get_secret(name=f"{P}/secrets/boxed")

    def fault(**rule):
        rule = {"cloud": "gcp", "resource": f"*secrets/boxed*", "times": 1, **rule}
        requests.post(f"{url}/_mcle/faults", json=rule).raise_for_status()

    fault(error={"code": "UNAVAILABLE", "status": 503, "message": "injected"})
    with pytest.raises(ex.ServiceUnavailable, match="injected"):
        c.get_secret(name=f"{P}/secrets/boxed", metadata=meta, retry=None)
    fault(latency_ms=2000)
    with pytest.raises(ex.DeadlineExceeded):
        c.get_secret(name=f"{P}/secrets/boxed", metadata=meta, retry=None, timeout=0.3)
    assert c.get_secret(name=f"{P}/secrets/boxed", metadata=meta).name


@pytest.fixture(scope="module")
def enforced():
    yield from start({"MCLE_IAM": "enforce"})


def test_iam_enforce_denies_with_error_info(enforced):
    c = secrets(enforced)
    name = c.create_secret(parent=P, secret_id="guarded", secret=AUTOMATIC).name
    binding = policy_pb2.Binding(role="roles/secretmanager.admin", members=["user:owner@example.com"])
    c.set_iam_policy(request={"resource": name, "policy": policy_pb2.Policy(bindings=[binding])})
    with pytest.raises(ex.PermissionDenied) as e:
        c.get_secret(name=name)
    assert "Permission 'secretmanager.secrets.get' denied" in e.value.message
    assert e.value.reason == "IAM_PERMISSION_DENIED" and e.value.domain == "iam.googleapis.com"
    assert e.value.metadata["permission"] == "secretmanager.secrets.get"


def test_unimplemented_methods_are_gaps(mcle):
    channel = grpc.insecure_channel(hostport(mcle))
    call = channel.unary_unary("/google.cloud.example.v1.Widgets/Get")
    with pytest.raises(grpc.RpcError) as e:
        call(b"")
    assert e.value.code() == grpc.StatusCode.UNIMPLEMENTED and "fidelity L0" in e.value.details()
    bad = channel.unary_unary("/google.cloud.secretmanager.v1.SecretManagerService/GetSecret")
    with pytest.raises(grpc.RpcError) as e:
        bad(b"\xff\xff\xff")
    assert e.value.code() == grpc.StatusCode.INTERNAL


def test_strict_run_fails_on_an_unimplemented_method(tmp_path):
    script = tmp_path / "call.py"
    script.write_text(
        "import os, grpc\n"
        "c = grpc.insecure_channel(os.environ['PUBSUB_EMULATOR_HOST'])\n"
        "try:\n"
        "    c.unary_unary('/google.cloud.example.v1.Widgets/Get')(b'')\n"
        "except grpc.RpcError:\n"
        "    pass\n")
    run = subprocess.run(
        [_binary(), "run", "--port", "0", "--strict", "--artifacts-dir", str(tmp_path), "--no-kafka", "--no-amqp",
         "--no-registry", "--no-dns", "--", sys.executable, str(script)])
    assert run.returncode == 10
