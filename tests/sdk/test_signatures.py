"""`MCLE_VERIFY_SIGNATURES=1`: what official SDKs sign is accepted, and a wrong signature made
with a key the emulator issued or was given is refused with the cloud's own error."""
import base64
import datetime
import json

import boto3
import oci
import pytest
import requests
from azure.core.credentials import AzureNamedKeyCredential
from azure.core.exceptions import HttpResponseError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.data.tables import TableSasPermissions, TableServiceClient, generate_table_sas
from azure.mgmt.resource.resources import ResourceManagementClient
from azure.mgmt.storage import StorageManagementClient
from azure.storage.blob import (AccountSasPermissions, BlobClient, BlobSasPermissions, BlobServiceClient,
                                ContainerClient, ContainerSasPermissions, ResourceTypes, generate_account_sas,
                                generate_blob_sas, generate_container_sas)
from azure.storage.queue import QueueClient, QueueSasPermissions, generate_queue_sas
from botocore.config import Config
from botocore.exceptions import ClientError
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

from conftest import start

SUB = "00000000-0000-0000-0000-000000000000"
RG = "rg-signatures"
ACCOUNT = "sigacct"
TENANCY = "ocid1.tenancy.oc1..signatures"
ODD = "a b/c+d=e&f é.txt"


@pytest.fixture(scope="module")
def mcle():
    yield from start({"MCLE_VERIFY_SIGNATURES": "1"})


def aws(url, service, key, secret, token=None, **config):
    return boto3.client(service, endpoint_url=url, region_name="us-east-1", aws_access_key_id=key,
                        aws_secret_access_key=secret, aws_session_token=token,
                        config=Config(retries={"total_max_attempts": 1}, signature_version="v4", **config))


def code(call):
    with pytest.raises(ClientError) as e:
        call()
    return e.value.response["Error"]["Code"], e.value.response["ResponseMetadata"]["HTTPStatusCode"]


@pytest.fixture(scope="module")
def access_key(mcle):
    iam = aws(mcle, "iam", "test", "test")
    iam.create_user(UserName="signer")
    return iam.create_access_key(UserName="signer")["AccessKey"]


def test_aws_headers(mcle, access_key):
    key, secret = access_key["AccessKeyId"], access_key["SecretAccessKey"]
    s3 = aws(mcle, "s3", key, secret)
    s3.create_bucket(Bucket="signed-bucket")
    s3.put_object(Bucket="signed-bucket", Key=ODD, Body=b"hello", Metadata={"note": "two  spaces"})
    assert s3.get_object(Bucket="signed-bucket", Key=ODD)["Body"].read() == b"hello"
    assert s3.list_objects_v2(Bucket="signed-bucket", Prefix="a b/c+", Delimiter="/")["KeyCount"] == 1
    sqs = aws(mcle, "sqs", key, secret)
    url = sqs.create_queue(QueueName="signed")["QueueUrl"]
    sqs.send_message(QueueUrl=url, MessageBody="é +&")
    aws(mcle, "dynamodb", key, secret).list_tables()
    aws(mcle, "lambda", key, secret).list_functions(MaxItems=5)
    aws(mcle, "apigateway", key, secret).get_rest_apis()
    sts = aws(mcle, "sts", key, secret)
    assert sts.get_caller_identity()["Arn"].endswith(":user/signer")

    bad = "x" * 40
    assert code(lambda: aws(mcle, "s3", key, bad).list_buckets()) == ("SignatureDoesNotMatch", 403)
    assert code(lambda: aws(mcle, "sts", key, bad).get_caller_identity()) == ("SignatureDoesNotMatch", 403)
    assert code(lambda: aws(mcle, "sqs", key, bad).list_queues())[0] in (
        "InvalidSignatureException", "SignatureDoesNotMatch")
    assert code(lambda: aws(mcle, "dynamodb", key, bad).list_tables()) == ("InvalidSignatureException", 400)

    # A key the emulator never issued is accepted, whatever it signs with.
    aws(mcle, "sts", "AKIAUNKNOWNKEY000000", "anything").get_caller_identity()

    session = sts.get_session_token()["Credentials"]
    temporary = (session["AccessKeyId"], session["SecretAccessKey"], session["SessionToken"])
    aws(mcle, "sts", *temporary).get_caller_identity()
    assert code(lambda: aws(mcle, "sts", temporary[0], bad, temporary[2]).get_caller_identity())[0] == \
        "SignatureDoesNotMatch"


def test_aws_presigned_and_virtual_hosts(mcle, access_key):
    key, secret = access_key["AccessKeyId"], access_key["SecretAccessKey"]
    s3 = aws(mcle, "s3", key, secret)
    s3.create_bucket(Bucket="presigned-bucket")
    params = {"Bucket": "presigned-bucket", "Key": ODD}
    put = s3.generate_presigned_url("put_object", Params=params)
    assert requests.put(put, data=b"body", timeout=10).status_code == 200
    get = s3.generate_presigned_url("get_object", Params=params)
    assert requests.get(get, timeout=10).content == b"body"
    forged = aws(mcle, "s3", key, "x" * 40).generate_presigned_url("get_object", Params=params)
    refused = requests.get(forged, timeout=10)
    assert refused.status_code == 403 and "SignatureDoesNotMatch" in refused.text
    moved = get.replace("presigned-bucket/", "presigned-bucket/other-")
    assert requests.get(moved, timeout=10).status_code == 403

    virtual = boto3.client("s3", endpoint_url="http://s3.us-east-1.amazonaws.com", region_name="us-east-1",
                           aws_access_key_id=key, aws_secret_access_key=secret,
                           config=Config(proxies={"http": mcle}, signature_version="s3v4",
                                         s3={"addressing_style": "virtual"}))
    virtual.put_object(Bucket="presigned-bucket", Key=ODD, Body=b"v")
    assert virtual.get_object(Bucket="presigned-bucket", Key=ODD)["Body"].read() == b"v"


class _Bearer(SansIOHTTPPolicy):
    token = "e30.eyJvaWQiOiJ0ZXN0In0."

    def on_request(self, request):
        request.http_request.headers["Authorization"] = f"Bearer {self.token}"


class _Unused:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture(scope="module")
def account_key(mcle):
    arm = dict(base_url=mcle, authentication_policy=_Bearer())
    ResourceManagementClient(_Unused(), SUB, **arm).resource_groups.create_or_update(RG, {"location": "eastus"})
    storage = StorageManagementClient(_Unused(), SUB, **arm)
    storage.storage_accounts.begin_create(RG, ACCOUNT, {
        "location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}}).result()
    listed = storage.storage_accounts.list_keys(RG, ACCOUNT)
    return (getattr(listed, "keys_property", None) or listed.keys)[0].value


WRONG = base64.b64encode(b"x" * 64).decode()


def refused(call, status=403, code="AuthenticationFailed"):
    with pytest.raises(HttpResponseError) as e:
        call()
    assert e.value.status_code == status
    assert code in str(e.value)


def endpoint(kind):
    return f"http://{ACCOUNT}.{kind}.core.windows.net"


def test_azure_shared_key(mcle, account_key):
    opts = dict(proxies={"http": mcle}, retry_total=0)

    def blobs(key):
        return BlobServiceClient(endpoint("blob"), credential={"account_name": ACCOUNT, "account_key": key}, **opts)

    container = blobs(account_key).create_container("signed", metadata={"a_b": "1", "a1": "2"})
    blob = container.get_blob_client(ODD)
    blob.upload_blob(b"hello", metadata={"x1": "  v "}, overwrite=True)
    assert blob.download_blob().readall() == b"hello"
    assert [b.name for b in container.list_blobs(name_starts_with="a b/", include=["metadata"])] == [ODD]
    refused(lambda: list(blobs(WRONG).list_containers()))

    queue = QueueClient(endpoint("queue"), "signed", credential={"account_name": ACCOUNT, "account_key": account_key},
                        **opts)
    queue.create_queue()
    queue.send_message("hi")
    refused(lambda: QueueClient(endpoint("queue"), "signed",
                                credential={"account_name": ACCOUNT, "account_key": WRONG}, **opts).send_message("x"))

    tables = TableServiceClient(endpoint("table"), credential=AzureNamedKeyCredential(ACCOUNT, account_key), **opts)
    table = tables.create_table("signed")
    table.create_entity({"PartitionKey": "p q", "RowKey": "r'1", "n": 1})
    assert table.get_entity("p q", "r'1")["n"] == 1
    wrong = TableServiceClient(endpoint("table"), credential=AzureNamedKeyCredential(ACCOUNT, WRONG), **opts)
    refused(lambda: list(wrong.list_tables()))

    # An account whose keys were never handed out: the signature is not judged.
    refused(lambda: list(BlobServiceClient(
        "http://elsewhere.blob.core.windows.net", credential={"account_name": "elsewhere", "account_key": WRONG},
        **opts).list_containers()), 404, "ResourceNotFound")


def test_azure_shared_access_signatures(mcle, account_key):
    opts = dict(proxies={"http": mcle}, retry_total=0)
    credential = {"account_name": ACCOUNT, "account_key": account_key}
    service = BlobServiceClient(endpoint("blob"), credential=credential, **opts)
    service.create_container("shared").upload_blob("dir/a b.txt", b"sas")
    until = datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(hours=1)

    def blob_url(key, **extra):
        token = generate_blob_sas(ACCOUNT, "shared", "dir/a b.txt", account_key=key, expiry=until,
                                  permission=BlobSasPermissions(read=True), **extra)
        return f"{endpoint('blob')}/shared/dir/a%20b.txt?{token}"

    good = BlobClient.from_blob_url(blob_url(account_key, content_type="text/plain",
                                             content_disposition="inline; filename=\"a.txt\""), **opts)
    assert good.download_blob().readall() == b"sas"
    refused(BlobClient.from_blob_url(blob_url(WRONG), **opts).download_blob)
    widened = blob_url(account_key).replace("sp=r", "sp=rw")
    refused(BlobClient.from_blob_url(widened, **opts).download_blob)

    token = generate_container_sas(ACCOUNT, "shared", account_key=account_key, expiry=until,
                                   permission=ContainerSasPermissions(read=True, list=True))
    names = ContainerClient.from_container_url(f"{endpoint('blob')}/shared?{token}", **opts).list_blob_names()
    assert list(names) == ["dir/a b.txt"]

    def account_sas(key):
        return generate_account_sas(ACCOUNT, key, ResourceTypes(service=True, container=True, object=True),
                                    AccountSasPermissions(read=True, list=True), until)

    assert list(BlobServiceClient(f"{endpoint('blob')}?{account_sas(account_key)}", **opts).list_containers())
    refused(lambda: list(BlobServiceClient(f"{endpoint('blob')}?{account_sas(WRONG)}", **opts).list_containers()))

    QueueClient(endpoint("queue"), "shared", credential=credential, **opts).create_queue()

    def queue(key):
        token = generate_queue_sas(ACCOUNT, "shared", key, permission=QueueSasPermissions(add=True), expiry=until)
        return QueueClient.from_queue_url(f"{endpoint('queue')}/shared?{token}", **opts)

    queue(account_key).send_message("by sas")
    refused(lambda: queue(WRONG).send_message("x"))

    tables = TableServiceClient(endpoint("table"), credential=AzureNamedKeyCredential(ACCOUNT, account_key), **opts)
    tables.create_table("Shared")

    def table(key):
        token = generate_table_sas(AzureNamedKeyCredential(ACCOUNT, key), "Shared",
                                   permission=TableSasPermissions(read=True, add=True), expiry=until)
        response = requests.get(f"{endpoint('table')}/Shared()?{token}", proxies={"http": mcle}, timeout=10,
                                headers={"Accept": "application/json;odata=nometadata"})
        return response.status_code

    assert (table(account_key), table(WRONG)) == (200, 403)


def forge(token):
    head, claims, signature = token.split(".")
    return f"{head}.{claims}.{'A' * len(signature)}"


def test_issued_tokens(mcle):
    issued = requests.post(f"{mcle}/{SUB}/oauth2/v2.0/token", timeout=10, data={
        "grant_type": "client_credentials", "client_id": "app", "client_secret": "s",
        "scope": "https://management.azure.com/.default"}).json()["access_token"]
    arm = f"{mcle}/subscriptions/{SUB}/resourcegroups?api-version=2021-04-01"

    def get(url, token):
        return requests.get(url, headers={"Authorization": f"Bearer {token}"}, timeout=10)

    assert get(arm, issued).status_code == 200
    bad = get(arm, forge(issued))
    assert bad.status_code == 401 and bad.json()["error"]["code"] == "InvalidAuthenticationToken"
    assert get(arm, _Bearer.token).status_code == 200

    identity = requests.get(f"{mcle}/computeMetadata/v1/instance/service-accounts/default/identity?audience=a",
                            headers={"Metadata-Flavor": "Google"}, timeout=10).text
    buckets = f"{mcle}/storage/v1/b?project=p"
    assert get(buckets, identity).status_code == 200
    bad = get(buckets, forge(identity))
    assert bad.status_code == 401
    assert get(buckets, "ya29.unknown").status_code == 200

    iam = requests.post(f"{mcle}/identity/token", timeout=10, data={
        "grant_type": "urn:ibm:params:oauth:grant-type:apikey", "apikey": "k"}).json()["access_token"]
    groups = f"{mcle}/v2/groups?account_id=a"
    assert get(groups, iam).status_code == 200
    assert get(groups, forge(iam)).status_code == 401


def test_oci_api_keys(mcle, tmp_path):
    def private_key(name):
        key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        path = tmp_path / name
        path.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                                           serialization.NoEncryption()))
        public = key.public_key().public_bytes(serialization.Encoding.PEM,
                                               serialization.PublicFormat.SubjectPublicKeyInfo)
        return str(path), public.decode()

    def client(kind, user, fingerprint, key_file):
        cfg = {"region": "us-ashburn-1", "tenancy": TENANCY, "user": user, "fingerprint": fingerprint,
               "key_file": key_file}
        signer = oci.signer.Signer(TENANCY, user, fingerprint, key_file)
        return kind(cfg, signer=signer, service_endpoint=mcle, retry_strategy=oci.retry.NoneRetryStrategy())

    key_file, public = private_key("mine.pem")
    other_file, _ = private_key("other.pem")
    # Not uploaded yet, so this key id is unknown and accepted.
    admin = client(oci.identity.IdentityClient, "ocid1.user.oc1..admin", ":".join(["aa"] * 16), other_file)
    user = admin.create_user(oci.identity.models.CreateUserDetails(
        compartment_id=TENANCY, name="signer", description="d")).data
    fingerprint = admin.upload_api_key(user.id, oci.identity.models.CreateApiKeyDetails(key=public)).data.fingerprint

    mine = client(oci.identity.IdentityClient, user.id, fingerprint, key_file)
    assert mine.get_user(user.id).data.name == "signer"
    mine.update_user(user.id, oci.identity.models.UpdateUserDetails(description="signed body"))
    assert [u.id for u in mine.list_users(TENANCY, name="signer").data] == [user.id]
    mine.list_users(TENANCY, name="two words:&+")
    storage = client(oci.object_storage.ObjectStorageClient, user.id, fingerprint, key_file)
    namespace = storage.get_namespace().data
    storage.create_bucket(namespace, oci.object_storage.models.CreateBucketDetails(
        compartment_id=TENANCY, name="signed"))
    storage.put_object(namespace, "signed", ODD, b"hello")
    assert storage.get_object(namespace, "signed", ODD).data.content == b"hello"

    stranger = client(oci.identity.IdentityClient, user.id, fingerprint, other_file)
    with pytest.raises(oci.exceptions.ServiceError) as e:
        stranger.get_user(user.id)
    assert (e.value.status, e.value.code) == (401, "NotAuthenticated")
