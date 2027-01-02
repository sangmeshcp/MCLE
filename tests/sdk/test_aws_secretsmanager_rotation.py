# verifies(L2): aws/secretsmanager: RotateSecret, CancelRotateSecret, ValidateResourcePolicy
# verifies(L2): aws/secretsmanager: ReplicateSecretToRegions, RemoveRegionsFromReplication, StopReplicationToReplica
import io
import json
import time
import zipfile

import boto3
import pytest
from botocore.exceptions import ClientError

ROTATE = """
import boto3

def handler(event, context):
    client = boto3.client("secretsmanager")
    arn, token, step = event["SecretId"], event["ClientRequestToken"], event["Step"]
    versions = client.describe_secret(SecretId=arn)["VersionIdsToStages"]
    assert "AWSPENDING" in versions[token]
    if step == "createSecret":
        client.put_secret_value(SecretId=arn, ClientRequestToken=token, SecretString="new", VersionStages=["AWSPENDING"])
    elif step == "testSecret":
        client.get_secret_value(SecretId=arn, VersionId=token, VersionStage="AWSPENDING")
    elif step == "finishSecret":
        current = next(v for v, s in versions.items() if "AWSCURRENT" in s)
        client.update_secret_version_stage(SecretId=arn, VersionStage="AWSCURRENT",
                                           MoveToVersionId=token, RemoveFromVersionId=current)
"""


def code(call):
    with pytest.raises(ClientError) as e:
        call()
    return e.value.response["Error"]["Code"]


def client(sandbox, service, region="us-east-1"):
    url, sb = sandbox
    return boto3.client(service, endpoint_url=url, region_name=region, aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def function(sandbox, name, source):
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w") as z:
        z.writestr("index.py", source)
    return client(sandbox, "lambda").create_function(
        FunctionName=name, Runtime="python3.12", Handler="index.handler", Timeout=30,
        Role="arn:aws:iam::000000000000:role/r", Code={"ZipFile": out.getvalue()})["FunctionArn"]


def test_rotation(sandbox):
    secrets = client(sandbox, "secretsmanager")
    secrets.create_secret(Name="db", SecretString="old")
    assert code(lambda: secrets.rotate_secret(SecretId="db")) == "InvalidRequestException"
    arn = function(sandbox, "rotate", ROTATE)
    assert code(lambda: secrets.rotate_secret(SecretId="db", RotationLambdaARN=arn,
                                              RotationRules={"ScheduleExpression": "cron(0 1 * * ? *)"})) == "InvalidParameterException"
    token = secrets.rotate_secret(SecretId="db", RotationLambdaARN=arn, RotationRules={"AutomaticallyAfterDays": 30})["VersionId"]
    for _ in range(100):
        got = secrets.describe_secret(SecretId="db")
        if "LastRotatedDate" in got:
            break
        time.sleep(0.2)
    assert got["RotationEnabled"] and got["NextRotationDate"] > got["LastRotatedDate"]
    assert "AWSCURRENT" in got["VersionIdsToStages"][token]
    assert secrets.get_secret_value(SecretId="db")["SecretString"] == "new"
    assert secrets.get_secret_value(SecretId="db", VersionStage="AWSPREVIOUS")["SecretString"] == "old"
    assert secrets.cancel_rotate_secret(SecretId="db")["Name"] == "db"
    assert secrets.describe_secret(SecretId="db")["RotationEnabled"] is False


def test_failed_rotation_stays_pending(sandbox):
    secrets = client(sandbox, "secretsmanager")
    secrets.create_secret(Name="stuck", SecretString="old")
    arn = function(sandbox, "broken", "def handler(event, context):\n    raise RuntimeError()\n")
    token = secrets.rotate_secret(SecretId="stuck", RotationLambdaARN=arn)["VersionId"]
    assert secrets.describe_secret(SecretId="stuck")["VersionIdsToStages"][token] == ["AWSPENDING"]
    assert code(lambda: secrets.rotate_secret(SecretId="stuck")) == "InvalidRequestException"
    secrets.update_secret_version_stage(SecretId="stuck", VersionStage="AWSPENDING", RemoveFromVersionId=token)
    assert token not in secrets.describe_secret(SecretId="stuck")["VersionIdsToStages"]


def test_replication(sandbox):
    here, there = client(sandbox, "secretsmanager"), client(sandbox, "secretsmanager", "eu-west-1")
    here.create_secret(Name="shared", SecretString="one", AddReplicaRegions=[{"Region": "eu-west-1"}])
    got = here.describe_secret(SecretId="shared")
    assert [(s["Region"], s["Status"]) for s in got["ReplicationStatus"]] == [("eu-west-1", "InSync")]
    replica = there.describe_secret(SecretId="shared")
    assert replica["PrimaryRegion"] == "us-east-1" and ":eu-west-1:" in replica["ARN"]
    here.put_secret_value(SecretId="shared", SecretString="two")
    here.tag_resource(SecretId="shared", Tags=[{"Key": "a", "Value": "1"}])
    assert there.get_secret_value(SecretId="shared")["SecretString"] == "two"
    assert there.describe_secret(SecretId="shared")["Tags"] == [{"Key": "a", "Value": "1"}]
    assert code(lambda: there.put_secret_value(SecretId="shared", SecretString="x")) == "InvalidRequestException"
    assert code(lambda: here.delete_secret(SecretId="shared")) == "InvalidParameterException"

    there.stop_replication_to_replica(SecretId="shared")
    there.put_secret_value(SecretId="shared", SecretString="own")
    assert here.get_secret_value(SecretId="shared")["SecretString"] == "two"
    assert not here.describe_secret(SecretId="shared").get("ReplicationStatus")

    failed = here.replicate_secret_to_regions(SecretId="shared", AddReplicaRegions=[{"Region": "eu-west-1"}])
    assert failed["ReplicationStatus"][0]["Status"] == "Failed"
    again = here.replicate_secret_to_regions(SecretId="shared", AddReplicaRegions=[{"Region": "eu-west-1"}],
                                             ForceOverwriteReplicaSecret=True)
    assert again["ReplicationStatus"][0]["Status"] == "InSync"
    here.remove_regions_from_replication(SecretId="shared", RemoveReplicaRegions=["eu-west-1"])
    assert code(lambda: there.describe_secret(SecretId="shared")) == "ResourceNotFoundException"


def test_validate_policy(sandbox):
    secrets = client(sandbox, "secretsmanager")
    secrets.create_secret(Name="p", SecretString="x")
    statement = {"Effect": "Allow", "Principal": {"AWS": "arn:aws:iam::000000000000:root"},
                 "Action": "secretsmanager:GetSecretValue", "Resource": "*"}
    policy = lambda **kw: json.dumps({"Version": "2012-10-17", "Statement": [{**statement, **kw}]})
    assert secrets.validate_resource_policy(SecretId="p", ResourcePolicy=policy())["PolicyValidationPassed"]
    public = secrets.validate_resource_policy(ResourcePolicy=policy(Principal="*"))
    assert not public["PolicyValidationPassed"] and public["ValidationErrors"][0]["CheckName"] == "BlockPublicAccess"
    assert code(lambda: secrets.put_resource_policy(SecretId="p", ResourcePolicy=policy(Principal="*"),
                                                    BlockPublicPolicy=True)) == "PublicPolicyException"
    assert code(lambda: secrets.validate_resource_policy(ResourcePolicy="{")) == "MalformedPolicyDocumentException"
