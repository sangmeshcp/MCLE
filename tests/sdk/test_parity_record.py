"""`mcle record` end to end (RFC 0019): official SDKs, with a second emulator standing in for
each cloud. No real cloud is reached: the upstream proxy here sends every cloud host to the
stand-in and refuses everything else, and only the stand-in's CA is trusted.
"""

import base64
import json
import os
import socket
import stat
import subprocess
import sys
import threading
import urllib.request

import pytest
from conftest import ROOT, _binary, start

SCENARIOS = os.path.join(ROOT, "tests", "parity", "scenarios")
SUFFIXES = (".amazonaws.com", ".vault.azure.net", ".googleapis.com", ".oraclecloud.com",
            ".cloud.ibm.com", ".microsoftonline.com")
SECRET_KEY = "Zr7Tq1Wm4Xs8Kd2Lp9Vb3Nc6Hy5Jf0Ga1Qe4Ru7"
ACCESS_KEY = "AKIAPARITYEXAMPLE123"
SECRET_VALUE = "correct-horse-battery-staple"


class StandIn:
    """A CONNECT proxy that resolves every cloud host to one address."""

    def __init__(self, port):
        self.port = port
        self.hosts = []
        self.server = socket.create_server(("127.0.0.1", 0))
        threading.Thread(target=self._accept, daemon=True).start()

    @property
    def url(self):
        return f"http://127.0.0.1:{self.server.getsockname()[1]}"

    def _accept(self):
        while True:
            try:
                conn, _ = self.server.accept()
            except OSError:
                return
            threading.Thread(target=self._serve, args=(conn,), daemon=True).start()

    def _serve(self, conn):
        head = b""
        while not head.endswith(b"\r\n\r\n"):
            byte = conn.recv(1)
            if not byte:
                return
            head += byte
        host = head.split()[1].decode().rsplit(":", 1)[0]
        self.hosts.append(host)
        if not host.endswith(SUFFIXES):
            conn.sendall(b"HTTP/1.1 403 Forbidden\r\n\r\n")
            conn.close()
            return
        remote = socket.create_connection(("127.0.0.1", self.port))
        conn.sendall(b"HTTP/1.1 200 Connection established\r\n\r\n")

        def pipe(a, b):
            try:
                while data := a.recv(65536):
                    b.sendall(data)
            except OSError:
                pass
            finally:
                try:
                    b.shutdown(socket.SHUT_WR)
                except OSError:
                    pass

        threading.Thread(target=pipe, args=(remote, conn), daemon=True).start()
        pipe(conn, remote)


@pytest.fixture(scope="module")
def cloud(tmp_path_factory):
    """(upstream proxy, CA file) of an emulator that plays the cloud."""
    directory = tmp_path_factory.mktemp("cloud")
    # Generated URLs name a cloud host, as a real cloud's do.
    env = {"MCLE_CA_DIR": str(directory / "ca"),
           "MCLE_PUBLIC_HOST": "https://sqs.us-east-1.amazonaws.com"}
    for url in start(env):
        ca = directory / "cloud-ca.pem"
        ca.write_bytes(urllib.request.urlopen(f"{url}/_mcle/ca.pem").read())
        proxy = StandIn(int(url.rsplit(":", 1)[1]))
        yield proxy, str(ca)
        proxy.server.close()


def environment(cloud):
    proxy, ca = cloud
    env = {k: v for k, v in os.environ.items()
           if not k.upper().startswith(("AWS_", "AZURE_", "GOOGLE_", "OCI_"))}
    env.pop("REQUESTS_CA_BUNDLE", None)
    env.update(HTTPS_PROXY=proxy.url, https_proxy=proxy.url, SSL_CERT_FILE=ca, NO_PROXY="",
               no_proxy="", AWS_ACCESS_KEY_ID=ACCESS_KEY, AWS_SECRET_ACCESS_KEY=SECRET_KEY,
               AWS_REGION="us-east-1", AWS_CONFIG_FILE=os.devnull,
               AWS_SHARED_CREDENTIALS_FILE=os.devnull, NETRC=os.devnull)
    return env


def record(cloud, tmp_path, name, command, expect=0, extra=None):
    out = tmp_path / "recording.jsonl"
    run = subprocess.run(
        [_binary(), "record", "--cloud", name, "--out", str(out), "--yes", "--", *command],
        env=environment(cloud) | (extra or {}), capture_output=True, text=True, timeout=120,
        stdin=subprocess.DEVNULL)
    assert run.returncode == expect, run.stderr
    return out, run


def checked(out):
    text = out.read_text()
    assert stat.S_IMODE(out.stat().st_mode) == 0o600
    for secret in (SECRET_KEY, ACCESS_KEY, SECRET_VALUE, base64.b64encode(SECRET_VALUE.encode()).decode(),
                   "AWS4-HMAC", "Bearer", "Signature"):
        assert secret not in text, f"{secret} is in the recording"
    check = subprocess.run([_binary(), "parity", "check", str(out)], capture_output=True, text=True)
    assert check.returncode == 0, check.stdout + check.stderr + text
    return [json.loads(line) for line in text.splitlines()[1:]]


@pytest.mark.parametrize("scenario", ["s3", "sqs", "iam"])
def test_aws_scenario(cloud, tmp_path, scenario):
    out, run = record(cloud, tmp_path, "aws",
                      [sys.executable, os.path.join(SCENARIOS, f"{scenario}.py")])
    calls = checked(out)
    assert "NOT DELETED" not in run.stdout, run.stdout
    every_case_is_recorded(scenario, calls)


def signed_in(tmp_path, scenario):
    """Dummy sign-in settings of the cloud the scenario is for, pointed at the stand-in."""
    if scenario == "keyvaultdata":
        return "azure", {"AZURE_KEYVAULT_URL": "https://parity-vault.vault.azure.net",
                         "AZURE_TENANT_ID": "00000000-0000-0000-0000-000000000001",
                         "AZURE_CLIENT_ID": "00000000-0000-0000-0000-0000000000c1",
                         "AZURE_CLIENT_SECRET": SECRET_KEY}
    if scenario == "secretmanager":
        adc = tmp_path / "adc.json"
        adc.write_text(json.dumps({"type": "authorized_user", "client_id": "parity",
                                   "client_secret": SECRET_KEY, "refresh_token": SECRET_KEY}))
        return "gcp", {"GOOGLE_APPLICATION_CREDENTIALS": str(adc),
                       "GOOGLE_CLOUD_PROJECT": "parity-project"}
    if scenario == "ons":
        from cryptography.hazmat.primitives import serialization
        from cryptography.hazmat.primitives.asymmetric import rsa

        key = tmp_path / "key.pem"
        key.write_bytes(rsa.generate_private_key(public_exponent=65537, key_size=2048).private_bytes(
            serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
            serialization.NoEncryption()))
        config = tmp_path / "oci-config"
        config.write_text(
            "[DEFAULT]\ntenancy=ocid1.tenancy.oc1..realtenancy\nuser=ocid1.user.oc1..realuser\n"
            f"fingerprint={':'.join(['00'] * 16)}\nkey_file={key}\nregion=us-ashburn-1\n")
        return "oci", {"OCI_CONFIG_FILE": str(config),
                       "OCI_COMPARTMENT_ID": "ocid1.compartment.oc1..realcompartment"}
    return "ibm", {"IBMCLOUD_API_KEY": SECRET_KEY, "IBMCLOUD_ACCOUNT_ID": "0123456789abcdef" * 2}


@pytest.mark.parametrize("scenario", ["keyvaultdata", "secretmanager", "ons", "resourcemanager"])
def test_scenario(cloud, tmp_path, scenario):
    name, settings = signed_in(tmp_path, scenario)
    settings["PARITY_SETTLE_SECONDS"] = "0"
    out, run = record(cloud, tmp_path, name,
                      [sys.executable, os.path.join(SCENARIOS, f"{scenario}.py")], extra=settings)
    calls = checked(out)
    assert "NOT DELETED" not in run.stdout, run.stdout
    for real in ("parity-vault", "parity-project", "realtenancy", "realcompartment", "0123456789abcdef" * 2):
        assert real not in out.read_text(), f"{real} is in the recording"
    every_case_is_recorded(scenario, calls)


def every_case_is_recorded(scenario, calls):
    with open(os.path.join(SCENARIOS, f"{scenario}.py")) as f:
        marked = [op.strip() for line in f if line.startswith("verifies(L3)")
                  for op in line.split(":", 2)[2].split(",")]
    assert marked
    for mark in marked:
        op, *errors = mark.split("!")
        assert any(c["op"] == op and c["status"] < 300 for c in calls), f"{op} has no success"
        for error in errors:
            assert any(c["op"] == op and c.get("error") == error for c in calls), mark


def test_azure_secret(cloud, tmp_path):
    script = tmp_path / "scenario.py"
    script.write_text(f"""
import time
from azure.core.credentials import AccessToken
from azure.keyvault.secrets import SecretClient

class Token:
    def get_token(self, *scopes, **kwargs):
        return AccessToken("{SECRET_KEY}", int(time.time()) + 3600)

client = SecretClient("https://parity-vault.vault.azure.net", Token())
client.set_secret("parity-r1", "{SECRET_VALUE}", content_type="text/plain")
assert client.get_secret("parity-r1").value == "{SECRET_VALUE}"
""")
    out, _ = record(cloud, tmp_path, "azure", [sys.executable, str(script)])
    calls = checked(out)
    # The SDK reads the latest version with its own operation.
    assert [c["op"] for c in calls] == ["SetSecret", "GetCurrentSecret"]
    assert "parity-vault" not in out.read_text()


def test_gcp_secret(cloud, tmp_path):
    script = tmp_path / "scenario.py"
    script.write_text(f"""
from google.cloud import secretmanager
from google.oauth2.credentials import Credentials

client = secretmanager.SecretManagerServiceClient(
    credentials=Credentials("ya29.{SECRET_KEY}"), transport="rest")
parent = "projects/parity-project"
secret = client.create_secret(parent=parent, secret_id="parity-r1",
                              secret={{"replication": {{"automatic": {{}}}}}})
client.add_secret_version(parent=secret.name, payload={{"data": b"{SECRET_VALUE}"}})
client.access_secret_version(name=secret.name + "/versions/latest")
client.delete_secret(name=secret.name)
""")
    out, _ = record(cloud, tmp_path, "gcp", [sys.executable, str(script)])
    assert len(checked(out)) == 4
    assert "parity-project" not in out.read_text()


def test_oci_topic(cloud, tmp_path):
    script = tmp_path / "scenario.py"
    script.write_text("""
import oci
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

key = rsa.generate_private_key(public_exponent=65537, key_size=2048).private_bytes(
    serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
    serialization.NoEncryption()).decode()
config = {"tenancy": "ocid1.tenancy.oc1..realtenancy", "user": "ocid1.user.oc1..realuser",
          "fingerprint": ":".join(["00"] * 16), "key_content": key, "region": "us-ashburn-1"}
client = oci.ons.NotificationControlPlaneClient(config)
topic = client.create_topic(oci.ons.models.CreateTopicDetails(
    name="parity-r1", compartment_id=config["tenancy"])).data
client.get_topic(topic.topic_id)
client.delete_topic(topic.topic_id)
""")
    out, _ = record(cloud, tmp_path, "oci", [sys.executable, str(script)])
    assert [c["op"] for c in checked(out)] == ["CreateTopic", "GetTopic", "DeleteTopic"]
    assert "realtenancy" not in out.read_text()


def test_ibm_resource_group(cloud, tmp_path):
    # The platform SDK is not among the test dependencies; `requests` follows the same proxy
    # and CA variables.
    script = tmp_path / "scenario.py"
    script.write_text(f"""
import requests
url = "https://resource-controller.cloud.ibm.com/v2/resource_groups"
auth = {{"Authorization": "Bearer {SECRET_KEY}"}}
made = requests.post(url, json={{"name": "parity-r1"}}, headers=auth)
made.raise_for_status()
one = url + "/" + made.json()["id"]
requests.get(one, headers=auth).raise_for_status()
requests.delete(one, headers=auth).raise_for_status()
""")
    out, _ = record(cloud, tmp_path, "ibm", [sys.executable, str(script)])
    assert len(checked(out)) == 3


def test_refusals(cloud, tmp_path):
    proxy, _ = cloud
    probe = tmp_path / "probe.py"
    probe.write_text("""
import os, socket, urllib.parse
proxy = urllib.parse.urlsplit(os.environ["HTTPS_PROXY"])
assert proxy.hostname == "127.0.0.1" and proxy.password
for auth in ("", "Proxy-Authorization: Basic bWNsZTp3cm9uZw==\\r\\n"):
    s = socket.create_connection((proxy.hostname, proxy.port))
    s.sendall(f"CONNECT sqs.us-east-1.amazonaws.com:443 HTTP/1.1\\r\\n{auth}\\r\\n".encode())
    assert s.recv(100).startswith(b"HTTP/1.1 407")
ca = os.environ["SSL_CERT_FILE"]
assert os.path.exists(ca) and "PRIVATE KEY" not in open(ca).read()
assert sorted(os.listdir(os.path.dirname(ca))) == ["bundle.pem", "ca.pem"]
open(os.environ["PROBE"], "w").write(os.path.dirname(ca))
""")
    seen = tmp_path / "seen"
    env = environment(cloud) | {"PROBE": str(seen)}
    out = tmp_path / "none.jsonl"
    command = [_binary(), "record", "--cloud", "aws", "--out", str(out)]

    refused = subprocess.run([*command, "--", sys.executable, str(probe)], env=env,
                             capture_output=True, text=True, stdin=subprocess.DEVNULL)
    assert refused.returncode == 2 and "--yes" in refused.stderr and not seen.exists()

    run = subprocess.run([*command, "--yes", "--", sys.executable, str(probe)], env=env,
                         capture_output=True, text=True)
    assert "nothing to record" in run.stderr and not out.exists(), run.stderr
    assert not os.path.exists(seen.read_text()), "the CA directory is left behind"

    empty = tmp_path / "empty.pem"
    empty.write_text("")
    no_roots = subprocess.run([*command, "--yes", "--", "true"],
                              env=env | {"SSL_CERT_FILE": str(empty)}, capture_output=True, text=True)
    assert no_roots.returncode == 2 and "certificate" in no_roots.stderr


def test_an_untrusted_cloud_is_not_reached(cloud, tmp_path):
    """The stand-in's certificate is not among the system's roots here."""
    script = tmp_path / "scenario.py"
    script.write_text("""
import boto3
from botocore.config import Config
boto3.client("sqs", region_name="us-east-1", config=Config(retries={"max_attempts": 1})).list_queues()
""")
    proxy, _ = cloud
    other = tmp_path / "other.pem"
    # Any certificate that did not sign the stand-in's.
    for url in start({"MCLE_CA_DIR": str(tmp_path / "other-ca")}):
        other.write_bytes(urllib.request.urlopen(f"{url}/_mcle/ca.pem").read())
    out, run = record((proxy, str(other)), tmp_path, "aws", [sys.executable, str(script)], expect=1)
    assert not out.exists() and "cannot reach sqs.us-east-1.amazonaws.com" in run.stderr
