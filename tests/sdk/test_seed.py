"""`examples/seed` applied at startup and read back with each cloud's own clients."""
import json
import os
import time
import zipfile

import boto3
import oci
import pytest
import requests
from azure.core.credentials import AccessToken
from azure.keyvault.secrets import SecretClient
from azure.storage.blob import BlobServiceClient
from botocore.config import Config
from botocore.exceptions import ClientError
from conftest import ROOT, start
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import pubsub_v1, secretmanager, storage
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import IamAccessGroupsV2, ResourceControllerV2
from test_oci_functions import _oci_clients

SEED = os.path.join(ROOT, "examples", "seed", "mcle.seed.yaml")
TEXT = b"hello from a file\n"
TENANCY = "ocid1.tenancy.oc1..mcle"


@pytest.fixture(scope="module")
def seeded():
    # Under `enforce`, so the grants a seed makes must not stop the rest of it.
    for url in start({"MCLE_SEED_FILE": SEED, "MCLE_IAM": "enforce", "MCLE_LRO_DELAY_MS": "50"}):
        deadline = time.time() + 30
        while requests.get(f"{url}/_mcle/ready", timeout=5).status_code != 200:
            assert time.time() < deadline, "seeding did not finish"
            time.sleep(0.05)
        yield url


@pytest.fixture
def open_iam(seeded):
    """Reads back with IAM out of the way."""
    requests.post(f"{seeded}/_mcle/iam/mode", json={"mode": "audit"}).raise_for_status()
    yield seeded
    requests.post(f"{seeded}/_mcle/iam/mode", json={"mode": "enforce"}).raise_for_status()


def aws(url, service):
    return boto3.client(service, endpoint_url=url, region_name="us-east-1", aws_access_key_id="test",
                        aws_secret_access_key="test", config=Config(s3={"addressing_style": "path"}))


def test_aws(seeded):
    s3 = aws(seeded, "s3")
    assert {b["Name"] for b in s3.list_buckets()["Buckets"]} == {"uploads", "assets"}
    assert s3.get_object(Bucket="assets", Key="docs/greeting.txt")["Body"].read() == TEXT
    assert s3.get_object(Bucket="assets", Key="motd.txt")["Body"].read() == b"hello"
    assert aws(seeded, "secretsmanager").get_secret_value(SecretId="db/password")["SecretString"] == "s3cret"
    assert aws(seeded, "ssm").get_parameter(Name="/app/level")["Parameter"]["Value"] == "debug"
    assert aws(seeded, "sqs").get_queue_url(QueueName="jobs")["QueueUrl"].endswith("/jobs")
    assert aws(seeded, "sns").list_topics()["Topics"][0]["TopicArn"].endswith(":events")
    out = aws(seeded, "lambda").invoke(FunctionName="hello", Payload=b'{"name": "aws"}')
    assert json.load(out["Payload"]) == {"greeting": "Hello, aws"}


def test_aws_grants_hold(seeded):
    iam = aws(seeded, "iam")
    assert iam.list_attached_role_policies(RoleName="app")["AttachedPolicies"][0]["PolicyName"] == "read-assets"
    key = iam.create_access_key(UserName="ci")["AccessKey"]
    s3 = boto3.client("s3", endpoint_url=seeded, region_name="us-east-1", aws_access_key_id=key["AccessKeyId"],
                      aws_secret_access_key=key["SecretAccessKey"], config=Config(s3={"addressing_style": "path"}))
    assert s3.get_object(Bucket="assets", Key="motd.txt")["Body"].read() == b"hello"
    with pytest.raises(ClientError) as e:
        s3.put_object(Bucket="assets", Key="motd.txt", Body=b"no")
    assert e.value.response["Error"]["Code"] == "AccessDenied"


class Token:
    def get_token(self, *_, **__):
        return AccessToken("e30.eyJvaWQiOiJ0ZXN0In0.", int(time.time()) + 3600)

    def get_token_info(self, *_, **__):
        return self.get_token()


def host_header(host):
    def hook(request):
        request.http_request.headers["Host"] = host
    return hook


def test_azure(open_iam, tmp_path):
    url = open_iam
    ca = tmp_path / "ca.pem"
    ca.write_bytes(requests.get(f"{url}/_mcle/ca.pem").content)
    blob = BlobServiceClient(url).get_blob_client("assets", "docs/greeting.txt")
    hook = host_header("seedassets.blob.core.windows.net")
    assert blob.download_blob(raw_request_hook=hook).readall() == TEXT
    vault = SecretClient(url.replace("http://", "https://"), Token(), verify_challenge_resource=False,
                         connection_verify=str(ca))
    assert vault.get_secret("db-password", raw_request_hook=host_header("seed-vault.vault.azure.net")).value == "s3cret"
    group = f"{url}/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/app/providers"
    arm = {"Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."}

    def names(path, version):
        r = requests.get(f"{group}/{path}?api-version={version}", headers=arm)
        r.raise_for_status()
        return [x["name"].rsplit("/", 1)[-1] for x in r.json()["value"]]

    assert names("Microsoft.Storage/storageAccounts/seedassets/queueServices/default/queues", "2023-01-01") == ["jobs"]
    assert names("Microsoft.Storage/storageAccounts/seedassets/tableServices/default/tables", "2023-01-01") == ["people"]
    assert names("Microsoft.ServiceBus/namespaces/seed-bus/queues", "2021-11-01") == ["orders"]
    assert names("Microsoft.ServiceBus/namespaces/seed-bus/topics/events/subscriptions", "2021-11-01") == ["audit"]
    assert len(names("Microsoft.Authorization/roleAssignments", "2022-04-01")) == 2
    r = requests.get(f"{url}/api/hello?name=azure", headers={"Host": "seed-hello.azurewebsites.net"})
    assert r.text == "Hello, azure"


def test_gcp(open_iam):
    url = open_iam
    env = requests.get(f"{url}/_mcle/env?cloud=gcp").json()
    project = env["GOOGLE_CLOUD_PROJECT"]
    kw = dict(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=url))
    gcs = storage.Client(project=project, credentials=AnonymousCredentials(), client_options={"api_endpoint": url})
    assert gcs.bucket("seed-assets").blob("docs/greeting.txt").download_as_bytes() == TEXT
    secrets = secretmanager.SecretManagerServiceClient(**kw)
    got = secrets.access_secret_version(name=f"projects/{project}/secrets/db-password/versions/latest")
    assert got.payload.data == b"s3cret"
    sub = pubsub_v1.SubscriberClient(**kw).get_subscription(subscription=f"projects/{project}/subscriptions/audit")
    assert sub.topic == f"projects/{project}/topics/events"
    policy = requests.post(f"{url}/v1/projects/{project}:getIamPolicy", json={},
                           headers={"Host": "cloudresourcemanager.googleapis.com"}).json()
    assert policy["bindings"] == [{"role": "roles/storage.objectViewer",
                                   "members": [f"serviceAccount:app-runner@{project}.iam.gserviceaccount.com"]}]
    r = requests.get(f"{url}/hello?name=gcp",
                     headers={"Host": f"us-central1-{project}.cloudfunctions.net"})
    assert r.text == "Hello, gcp"


def test_oci(open_iam, tmp_path):
    url = open_iam
    mgmt, invoke = _oci_clients(url, tmp_path)
    cfg, signer = mgmt.base_client.config, mgmt.base_client.signer

    def client(cls):
        return cls(cfg, signer=signer, service_endpoint=url)

    assert client(oci.object_storage.ObjectStorageClient).get_object(
        "mcle", "assets", "docs/greeting.txt").data.content == TEXT
    vaults = client(oci.vault.VaultsClient)
    assert [s.secret_name for s in vaults.list_secrets(TENANCY).data] == ["db-password"]
    bundle = client(oci.secrets.SecretsClient).get_secret_bundle(vaults.list_secrets(TENANCY).data[0].id).data
    assert bundle.secret_bundle_content.content == "czNjcmV0"
    assert [q.display_name for q in client(oci.queue.QueueAdminClient).list_queues(
        compartment_id=TENANCY).data.items] == ["jobs"]
    assert [t.name for t in client(oci.ons.NotificationControlPlaneClient).list_topics(TENANCY).data] == ["events"]
    identity = client(oci.identity.IdentityClient)
    user = identity.list_users(TENANCY, name="ci").data[0]
    group = identity.list_groups(TENANCY, name="readers").data[0]
    assert [m.group_id for m in identity.list_user_group_memberships(TENANCY, user_id=user.id).data] == [group.id]
    assert {p.name for p in identity.list_policies(TENANCY).data} >= {"read-assets", "functions-read"}
    app = mgmt.list_applications(TENANCY).data[0]
    fn = mgmt.list_functions(app.id).data[0]
    out = invoke.invoke_function(fn.id, invoke_function_body='{"name": "oci"}').data
    assert json.loads(out.content) == {"greeting": "Hello, oci"}


def test_ibm(open_iam):
    url = open_iam
    auth = IAMAuthenticator("any-api-key", url=url)
    rc = ResourceControllerV2(authenticator=auth)
    rc.set_service_url(url)
    found = {i["resource_id"]: i for i in rc.list_resource_instances(name="mcle-seed").get_result()["resources"]}
    assert {"cloud-object-storage", "secrets-manager", "messagehub"} <= set(found)
    token = {"Authorization": f"Bearer {auth.token_manager.get_token()}"}

    def get(host, path):
        r = requests.get(url + path, headers={**token, "Host": host})
        r.raise_for_status()
        return r

    assert get("s3.us-south.cloud-object-storage.appdomain.cloud", "/seed-assets/docs/greeting.txt").content == TEXT
    host = f"{found['secrets-manager']['guid']}.us-south.secrets-manager.appdomain.cloud"
    secret = get(host, "/api/v2/secrets").json()["secrets"][0]
    assert get(host, f"/api/v2/secrets/{secret['id']}").json()["payload"] == "s3cret"
    keys = rc.list_resource_keys_for_instance(found["messagehub"]["id"]).get_result()["resources"]
    topics = get(keys[0]["credentials"]["kafka_admin_url"].removeprefix("https://"), "/admin/topics").json()
    assert [(t["name"], t["partitions"]) for t in topics] == [("events", 2)]
    groups = IamAccessGroupsV2(authenticator=auth)
    groups.set_service_url(url)
    account = found["messagehub"]["account_id"]
    readers = [g for g in groups.list_access_groups(account).get_result()["groups"] if g["name"] == "readers"]
    members = groups.list_access_group_members(readers[0]["id"]).get_result()["members"]
    assert len(members) == 1 and members[0]["iam_id"].startswith("iam-ServiceId-")
    ce = "api.us-south.codeengine.cloud.ibm.com"
    project = get(ce, "/v2/projects").json()["projects"][0]["id"]
    fn = get(ce, f"/v2/projects/{project}/functions/hello").json()
    r = requests.get(f"{url}/?name=ibm", headers={"Host": fn["endpoint"].removeprefix("https://")})
    assert r.text == "Hello, ibm"


def test_seeding_over_http(seeded):
    """Seeds again under `enforce`, in one sandbox, after grants exist."""
    def seed(doc):
        r = requests.post(f"{seeded}/_mcle/seed", data=doc, headers={"x-mcle-sandbox": "again"})
        return r.status_code, r.text

    grants = """
azure:
  identities: [a, b]
  role_assignments: [{role: Reader, identity: a}, {role: Contributor, identity: b}]
gcp:
  iam: [{role: roles/viewer, members: [allUsers]}]
oci:
  policies: [{name: one, statements: [Allow any-user to read buckets in tenancy]}]
ibm:
  service_ids: [a]
  policies: [{service_id: a, roles: [Viewer]}]
"""
    assert seed(grants)[0] == 200
    assert seed("azure: {service_buses: [late]}\ngcp: {topics: [late]}\noci: {queues: [late]}\n"
                "ibm: {buckets: [late-bucket]}\n")[0] == 200

    # Local files belong to seed files, and are refused before anything is created.
    status, text = seed("aws:\n  queues: [never]\n  buckets:\n"
                        "    - {name: b, objects: [{key: k, file: /etc/hostname}]}\n")
    assert status == 400 and "only a seed file can name local files" in text
    status, text = seed("aws: {functions: [{name: f, runtime: python3.12, handler: a.b, code: /etc}]}")
    assert status == 400 and "only a seed file" in text
    sqs = boto3.client("sqs", endpoint_url=seeded, region_name="us-east-1", aws_access_key_id="test",
                       aws_secret_access_key="test")
    sqs.meta.events.register("before-send.sqs.*", lambda request, **_: request.headers.update(
        {"x-mcle-sandbox": "again"}))
    assert "QueueUrls" not in sqs.list_queues()
    r = requests.get(seeded, headers={"x-mcle-sandbox": "again", "Host": "s3.amazonaws.com"})
    assert r.status_code == 200 and "<Name>b</Name>" not in r.text and "late-aws" not in r.text, r.text

    status, text = seed("heroku:")
    assert status == 400 and "unsupported seed key" in text

    status, text = seed("gcp: {topic: [a]}")
    assert status == 400 and "`gcp`" in text and "unknown field `topic`" in text


def test_owner_header_needs_the_key(seeded):
    doc = {"compartmentId": TENANCY, "name": "forged"}
    r = requests.post(f"{seeded}/20181201/topics", json=doc,
                      headers={"Host": "notification.us-ashburn-1.oraclecloud.com", "x-mcle-owner": "guess"})
    assert r.status_code in (401, 403, 404)


OTHER_KEYS = """
aws:
  region: eu-west-1
  buckets: [far-bucket]
  roles:
    - plain
    - name: deployer
      trust:
        Version: "2012-10-17"
        Statement: [{Effect: Allow, Principal: {AWS: "*"}, Action: "sts:AssumeRole"}]
      policies: ["arn:aws:iam::aws:policy/ReadOnlyAccess"]
      policy:
        Version: "2012-10-17"
        Statement: [{Effect: Allow, Action: "sqs:*", Resource: "*"}]
  functions:
    - {name: zipped, runtime: python3.12, handler: app.handler, code: code.zip, timeout: 7, memory: 256}
azure:
  location: westeurope
  resource_groups: [extra]
  role_assignments:
    - role: Reader
      principal_id: 11111111-2222-3333-4444-555555555555
      scope: /subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/extra
gcp:
  project: demo
  region: europe-west1
  topics: [events]
  service_accounts: [all-runner]
  iam: [{role: roles/viewer, members: [all-runner, allUsers]}]
  functions:
    - {name: on-event, runtime: python312, entry_point: on_event, code: gcp, topic: events, environment: {OUT: "%s"}}
oci:
  region: eu-frankfurt-1
  secrets:
    - {name: a, value: 1, vault: mine}
    - {name: b, value: 2, vault: mine}
ibm:
  region: eu-de
  instance: mine
  service_ids: [worker]
  policies:
    - {service_id: worker, roles: [Writer], service: cloud-object-storage, attributes: {resource: b1, resourceType: bucket}}
requests:
  - method: POST
    path: /v1/projects/demo/topics/events:publish
    headers:
      host: pubsub.googleapis.com
    body: {messages: [{data: aGVsbG8=}]}
"""

ON_EVENT = """
import base64, os
import functions_framework

@functions_framework.cloud_event
def on_event(event):
    with open(os.environ["OUT"], "wb") as f:
        f.write(base64.b64decode(event.data["message"]["data"]))
"""


def test_other_keys(tmp_path):
    with zipfile.ZipFile(tmp_path / "code.zip", "w") as z:
        z.writestr("app.py", "def handler(event, context):\n    return 'zip'\n")
    (tmp_path / "gcp").mkdir()
    (tmp_path / "gcp" / "main.py").write_text(ON_EVENT)
    out = tmp_path / "out"
    seed = tmp_path / "mcle.seed.yaml"
    seed.write_text(OTHER_KEYS % out)
    for url in start({"MCLE_SEED_FILE": str(seed)}):
        deadline = time.time() + 30
        while requests.get(f"{url}/_mcle/ready", timeout=5).status_code != 200 or not out.exists():
            assert time.time() < deadline
            time.sleep(0.05)
        kw = dict(endpoint_url=url, region_name="eu-west-1", aws_access_key_id="test", aws_secret_access_key="test")
        assert boto3.client("s3", **kw).get_bucket_location(Bucket="far-bucket")["LocationConstraint"] == "eu-west-1"
        iam = boto3.client("iam", **kw)
        assert iam.get_role(RoleName="plain")
        assert iam.list_role_policies(RoleName="deployer")["PolicyNames"] == ["seed"]
        fn = boto3.client("lambda", **kw)
        config = fn.get_function_configuration(FunctionName="zipped")
        assert (config["Timeout"], config["MemorySize"]) == (7, 256)
        assert json.load(fn.invoke(FunctionName="zipped")["Payload"]) == "zip"

        arm = {"Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."}
        group = f"{url}/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/extra"
        assert requests.get(f"{group}?api-version=2021-04-01", headers=arm).json()["location"] == "westeurope"
        granted = requests.get(f"{group}/providers/Microsoft.Authorization/roleAssignments?api-version=2022-04-01",
                               headers=arm).json()["value"]
        assert [g["properties"]["principalId"] for g in granted] == ["11111111-2222-3333-4444-555555555555"]

        policy = requests.post(f"{url}/v1/projects/demo:getIamPolicy", json={},
                               headers={"Host": "cloudresourcemanager.googleapis.com"}).json()
        assert policy["bindings"] == [{"role": "roles/viewer", "members": [
            "serviceAccount:all-runner@demo.iam.gserviceaccount.com", "allUsers"]}]

        while out.read_bytes() != b"hello":
            assert time.time() < deadline
            time.sleep(0.05)

        vaults = requests.get(f"{url}/20180608/vaults?compartmentId={TENANCY}",
                              headers={"Host": "kms.eu-frankfurt-1.oraclecloud.com"}).json()
        assert [v["displayName"] for v in vaults] == ["mine"]

        auth = IAMAuthenticator("any-api-key", url=url)
        iam_ibm = {"Authorization": f"Bearer {auth.token_manager.get_token()}", "Host": "iam.cloud.ibm.com"}
        account = requests.get(f"{url}/v2/resource_groups?default=true",
                               headers={**iam_ibm, "Host": "resource-controller.cloud.ibm.com"}
                               ).json()["resources"][0]["account_id"]
        policies = requests.get(f"{url}/v1/policies?account_id={account}", headers=iam_ibm).json()["policies"]
        assert policies[0]["roles"][0]["role_id"].endswith("serviceRole:Writer")
        assert {"resource", "resourceType"} <= {a["name"] for a in policies[0]["resources"][0]["attributes"]}
