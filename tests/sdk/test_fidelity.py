"""What MCLE does not emulate must say so, in the caller's protocol, and be reported as L0."""

import json
import os
import subprocess
import sys
import urllib.error
import urllib.request

import boto3
import grpc
import pytest
from azure.core.exceptions import HttpResponseError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.resource.resources import ResourceManagementClient
from botocore.config import Config
from botocore.exceptions import ClientError
from google.api_core import exceptions as gexc
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import pubsub_v1

from conftest import _binary

SUB = "00000000-0000-0000-0000-000000000000"

# (boto3 service, operation, arguments, service the report names)
UNMODELLED = [
    ("appsync", "list_graphql_apis", {}, "appsync"),
    ("scheduler", "list_schedules", {}, "scheduler"),
    ("pipes", "list_pipes", {}, "pipes"),
    ("kafka", "list_clusters", {}, "kafka"),
    ("opensearch", "list_domain_names", {}, "es"),
    ("athena", "list_work_groups", {}, "athena"),
    ("bedrock", "list_foundation_models", {}, "bedrock"),
    ("efs", "describe_file_systems", {}, "elasticfilesystem"),
    ("elb", "describe_load_balancers", {}, "elb"),
]


def aws(url, service, key="test"):
    return boto3.client(service, endpoint_url=url, region_name="us-east-1", aws_access_key_id=key,
                        aws_secret_access_key="test", config=Config(retries={"max_attempts": 1}))


def report(url, sandbox="default"):
    req = urllib.request.Request(f"{url}/_mcle/report?format=json", headers={"x-mcle-sandbox": sandbox})
    return json.load(urllib.request.urlopen(req))


@pytest.mark.parametrize("service,op,args,named", UNMODELLED, ids=[u[0] for u in UNMODELLED])
def test_unmodelled_service_is_not_implemented(mcle, service, op, args, named):
    with pytest.raises(ClientError) as e:
        getattr(aws(mcle, service), op)(**args)
    assert e.value.response["Error"]["Code"] == "NotImplementedException"
    assert e.value.response["ResponseMetadata"]["HTTPStatusCode"] == 501
    calls = [(c["service"], c["level"]) for c in report(mcle)["entries"]]
    assert (named, "L0") in calls


def test_unmodelled_google_host_is_not_implemented(mcle):
    req = urllib.request.Request(f"{mcle}/v1/projects/p/locations/us-central1/clusters",
                                 headers={"Host": "managedkafka.googleapis.com"})
    with pytest.raises(urllib.error.HTTPError) as e:
        urllib.request.urlopen(req)
    assert e.value.code == 501
    assert json.load(e.value)["error"]["status"] == "UNIMPLEMENTED"
    assert any(c["service"] == "managedkafka" and c["level"] == "L0" for c in report(mcle)["entries"])


def test_document_databases_still_answer_as_rds(mcle):
    assert "DBClusters" in aws(mcle, "docdb").describe_db_clusters()
    assert "DBClusters" in aws(mcle, "neptune").describe_db_clusters()


STRICT_SCRIPT = """
import os, urllib.error, urllib.request
import boto3
for service, op in [("scheduler", "list_schedules"), ("elb", "describe_load_balancers")]:
    try:
        getattr(boto3.client(service), op)()
    except Exception as e:
        print(e)
try:
    urllib.request.urlopen(urllib.request.Request(
        os.environ["MCLE_ENDPOINT"] + "/v1/projects/p/locations/us-central1/clusters",
        headers={"Host": "managedkafka.googleapis.com"}))
except urllib.error.HTTPError as e:
    print(e)
"""


def test_strict_run_fails_on_unmodelled_services(tmp_path):
    env = {**os.environ, "NO_PROXY": "localhost,127.0.0.1"}
    run = subprocess.run([_binary(), "run", "--strict=L1", "--artifacts-dir", str(tmp_path), "--",
                          sys.executable, "-c", STRICT_SCRIPT], env=env, capture_output=True, text=True, timeout=120)
    assert run.returncode == 10, run.stdout + run.stderr
    violations = json.loads((tmp_path / "report.json").read_text())["violations"]
    assert [v.split("/")[1] for v in violations] == ["elb", "scheduler", "managedkafka"]


def test_an_unserved_grpc_method_raises_unimplemented(mcle):
    name = "/google.pubsub.v1.Publisher/NoSuchMethod"
    with grpc.insecure_channel(mcle.removeprefix("http://")) as channel:
        with pytest.raises(grpc.RpcError) as e:
            channel.unary_unary(name)(b"", timeout=10)
    assert e.value.code() == grpc.StatusCode.UNIMPLEMENTED
    assert "REST transport" in e.value.details() and "EMULATOR_HOST" in e.value.details()
    assert any(c["op"] == "NoSuchMethod" and c["service"] == "google.pubsub.v1.Publisher" and c["level"] == "L0"
               for c in report(mcle)["entries"])


def test_pubsub_over_rest_needs_the_emulator_variable_unset(mcle, monkeypatch):
    monkeypatch.delenv("PUBSUB_EMULATOR_HOST", raising=False)
    publisher = pubsub_v1.PublisherClient(transport="rest", credentials=AnonymousCredentials(),
                                          client_options=ClientOptions(api_endpoint=mcle))
    name = "projects/mcle-project/topics/over-rest"
    assert publisher.create_topic(name=name).name == name
    publisher.delete_topic(topic=name)


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


def test_arm_template_deployment_does_not_fake_success(mcle):
    client = ResourceManagementClient(_UnusedCredential(), SUB, base_url=mcle, authentication_policy=_Bearer())
    client.resource_groups.create_or_update("deploy-rg", {"location": "eastus"})
    ident = dict(resource_group_name="deploy-rg", resource_provider_namespace="Microsoft.Resources",
                 parent_resource_path="", resource_type="deployments", resource_name="d", api_version="2021-04-01")
    account = {"type": "Microsoft.Storage/storageAccounts", "name": "deploysa", "apiVersion": "2023-01-01",
               "location": "eastus"}
    machine = {"type": "Microsoft.Compute/virtualMachines", "name": "vm", "apiVersion": "2023-01-01"}

    def deployment(*resources):
        return {"properties": {"mode": "Incremental", "template": {"resources": list(resources)}}}

    with pytest.raises(HttpResponseError) as e:
        client.resources.begin_create_or_update(**ident, parameters=deployment(account, machine)).result()
    assert (e.value.status_code, e.value.error.code) == (400, "InvalidTemplateDeployment")
    assert list(client.resources.list_by_resource_group("deploy-rg")) == []
    done = client.resources.begin_create_or_update(**ident, parameters=deployment(account)).result()
    assert done.properties["provisioningState"] == "Succeeded"
    assert [r.name for r in client.resources.list_by_resource_group("deploy-rg")] == ["deploysa"]
    client.resource_groups.begin_delete("deploy-rg").result()


def test_twelve_digit_access_keys_are_separate_accounts(mcle):
    a, b = aws(mcle, "sqs", "111111111111"), aws(mcle, "sqs", "222222222222")
    url = a.create_queue(QueueName="per-account")["QueueUrl"]
    assert "/111111111111/" in url
    with pytest.raises(ClientError) as e:
        b.get_queue_url(QueueName="per-account")
    assert e.value.response["Error"]["Code"] in ("AWS.SimpleQueueService.NonExistentQueue", "QueueDoesNotExist")
    assert aws(mcle, "sts", "111111111111").get_caller_identity()["Account"] == "111111111111"
    assert aws(mcle, "sts").get_caller_identity()["Account"] == "000000000000"
    west = boto3.client("sqs", endpoint_url=mcle, region_name="eu-west-1", aws_access_key_id="111111111111",
                        aws_secret_access_key="test")
    with pytest.raises(ClientError):
        west.get_queue_url(QueueName="per-account")
    a.delete_queue(QueueUrl=url)


@pytest.mark.parametrize("version", ["s3", "s3v4"])
def test_presigned_urls_reach_the_signers_account(mcle, version):
    s3 = boto3.client("s3", endpoint_url=mcle, region_name="us-east-1", aws_access_key_id="333333333333",
                      aws_secret_access_key="test", config=Config(signature_version=version))
    bucket = f"presign-account-{version}"
    s3.create_bucket(Bucket=bucket)
    s3.put_object(Bucket=bucket, Key="k", Body=b"hi")
    url = s3.generate_presigned_url("get_object", Params={"Bucket": bucket, "Key": "k"})
    assert urllib.request.urlopen(url).read() == b"hi"
