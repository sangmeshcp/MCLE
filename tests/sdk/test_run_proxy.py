"""`mcle run --proxy`: official SDKs with their default endpoints. Each program runs as the
command MCLE starts, with no endpoint set; the coverage report shows that its calls arrived."""

import json
import os
import subprocess
import sys

import pytest
from conftest import _binary

AZURE = """
import os
from azure.identity import DefaultAzureCredential
from azure.keyvault.secrets import SecretClient
from azure.mgmt.resource.resources import ResourceManagementClient
os.environ.pop("AZURE_AUTHORITY_HOST", None)
credential = DefaultAzureCredential()
groups = ResourceManagementClient(credential, os.environ["AZURE_SUBSCRIPTION_ID"]).resource_groups
groups.create_or_update("proxy-rg", {"location": "eastus"})
assert groups.get("proxy-rg").location == "eastus"
secrets = SecretClient("https://proxyvault.vault.azure.net", credential)
secrets.set_secret("greeting", "hello")
assert secrets.get_secret("greeting").value == "hello"
"""

GCP = """
import os
from google.cloud import secretmanager
project = "projects/" + os.environ["GOOGLE_CLOUD_PROJECT"]
for transport in ("grpc", "rest"):
    client = secretmanager.SecretManagerServiceClient(transport=transport)
    secret = client.create_secret(parent=project, secret_id="proxy-" + transport,
                                  secret={"replication": {"automatic": {}}})
    client.add_secret_version(parent=secret.name, payload={"data": b"hello"})
    latest = client.access_secret_version(name=secret.name + "/versions/latest")
    assert latest.payload.data == b"hello"

# A V4 signed URL at the default host, used with no SDK.
import datetime
import requests
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa
from google.cloud import storage
from google.oauth2 import service_account
key = rsa.generate_private_key(public_exponent=65537, key_size=2048).private_bytes(
    serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption())
signer = service_account.Credentials.from_service_account_info(
    {"client_email": "s@p.iam.gserviceaccount.com", "private_key": key.decode(), "token_uri": "x:"})
os.environ.pop("STORAGE_EMULATOR_HOST", None)
client = storage.Client()
client.create_bucket("proxy-signed")
blob = client.bucket("proxy-signed").blob("a/b")
sign = lambda method: blob.generate_signed_url(version="v4", method=method, credentials=signer,
                                                expiration=datetime.timedelta(minutes=5))
assert sign("PUT").startswith("https://storage.googleapis.com/proxy-signed/a/b?")
requests.put(sign("PUT"), data=b"hello").raise_for_status()
assert requests.get(sign("GET")).content == b"hello"
"""

OCI = """
import os
import oci
config = oci.config.from_file(os.environ["OCI_CONFIG_FILE"])
client = oci.ons.NotificationControlPlaneClient(config)
topic = client.create_topic(oci.ons.models.CreateTopicDetails(
    name="proxy-topic", compartment_id=config["tenancy"])).data
assert client.get_topic(topic.topic_id).data.name == "proxy-topic"
"""

IBM = """
import os
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import ResourceManagerV2
client = ResourceManagerV2(authenticator=IAMAuthenticator(os.environ["IC_API_KEY"]))
made = client.create_resource_group(name="proxy-group", account_id="a" * 32).get_result()
assert client.get_resource_group(made["id"]).get_result()["name"] == "proxy-group"
"""

AWS = """
import os
import boto3
assert "AWS_ENDPOINT_URL" not in os.environ
s3 = boto3.client("s3", region_name="us-east-1")
s3.create_bucket(Bucket="proxy-bucket")
s3.put_object(Bucket="proxy-bucket", Key="k", Body=b"hello")
assert s3.get_object(Bucket="proxy-bucket", Key="k")["Body"].read() == b"hello"
"""

CURL = """
import subprocess
out = subprocess.run(["curl", "-sS", "-o", "/dev/null", "-w", "%{http_code} %{ssl_verify_result}",
                      "https://sts.amazonaws.com/"], capture_output=True, text=True, check=True)
assert out.stdout.split()[1] == "0", out.stdout
"""

# Where the command finds the CA, checked from inside and again after MCLE exits.
CERTIFICATES = """
import os, stat, sys
directory = os.path.dirname(os.environ["SSL_CERT_FILE"])
assert stat.S_IMODE(os.stat(directory).st_mode) == 0o700
assert not os.path.exists(os.path.join(directory, "ca.key"))
for name in ("REQUESTS_CA_BUNDLE", "CURL_CA_BUNDLE", "AWS_CA_BUNDLE",
             "GRPC_DEFAULT_SSL_ROOTS_FILE_PATH", "CLOUDSDK_CORE_CUSTOM_CA_CERTS_FILE"):
    assert os.environ[name] == os.environ["SSL_CERT_FILE"], name
assert os.environ["NODE_EXTRA_CA_CERTS"] == os.path.join(directory, "ca.pem")
assert os.environ["OCI_CONFIG_FILE"].startswith(directory)
assert os.environ["HTTPS_PROXY"].startswith("http://127.0.0.1:")
print(directory)
"""


def run(tmp_path, program, *flags, proxy=True):
    """Runs `program` under `mcle run`, away from the machine's own CA and cloud settings."""
    dropped = ("MCLE_", "AWS_", "AZURE_", "ARM_", "GOOGLE_", "OCI_", "IBMCLOUD_", "IC_")
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(dropped) and k.lower() not in ("https_proxy", "http_proxy", "all_proxy")}
    env["HOME"] = str(tmp_path)
    env["NETRC"] = os.devnull
    env.pop("XDG_DATA_HOME", None)
    report = tmp_path / "report"
    command = [_binary(), "run", *(["--proxy"] if proxy else []), "--artifacts-dir", str(report),
               *flags, "--", sys.executable, "-c", program]
    done = subprocess.run(command, env=env, capture_output=True, text=True, timeout=120)
    calls = json.loads((report / "report.json").read_text()) if (report / "report.json").exists() else None
    return done, json.dumps(calls)


@pytest.mark.parametrize("program,services", [
    (AZURE, ("keyvaultdata", "arm")),
    (GCP, ("secretmanager", "storage")),
    (OCI, ("ons",)),
    (IBM, ("resourcemanager",)),
    (AWS, ("s3",)),
], ids=["azure", "gcp", "oci", "ibm", "aws"])
def test_sdks_use_their_default_endpoints(tmp_path, program, services):
    done, calls = run(tmp_path, program)
    assert done.returncode == 0, done.stderr
    for service in services:
        assert f'"service": "{service}"' in calls, calls


def test_curl_trusts_the_ca(tmp_path):
    done, _ = run(tmp_path, CURL)
    assert done.returncode == 0, done.stderr


def test_the_ca_is_for_this_run_only(tmp_path):
    done, _ = run(tmp_path, CERTIFICATES)
    assert done.returncode == 0, done.stderr
    assert not os.path.exists(done.stdout.split()[-1])
    assert not (tmp_path / ".local" / "share" / "mcle").exists()


def test_without_proxy_nothing_is_set(tmp_path):
    program = "import os; assert 'HTTPS_PROXY' not in os.environ; assert os.environ['AWS_ENDPOINT_URL']"
    done, _ = run(tmp_path, program, proxy=False)
    assert done.returncode == 0, done.stderr


def test_proxy_needs_tls(tmp_path):
    done, _ = run(tmp_path, "pass", "--no-tls")
    assert done.returncode != 0
    assert "--no-tls" in done.stderr
