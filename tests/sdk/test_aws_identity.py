# verifies(L2): aws/sts: GetCallerIdentity, AssumeRole, AssumeRoleWithWebIdentity, GetSessionToken
# verifies(L2): aws/imds: PutToken, ListRoles, GetRoleCredentials
# verifies(L2): aws/imds: GetInstanceId, GetRegion, GetAvailabilityZone, GetIamInfo, GetIdentityDocument
import base64
import json
import os
import subprocess
import sys

import boto3
import pytest
import requests
from botocore.exceptions import ClientError
from botocore.utils import IMDSFetcher, InstanceMetadataFetcher, InstanceMetadataRegionFetcher
from conftest import start


def client(url, **creds):
    creds = creds or {"aws_access_key_id": "AKIDEXAMPLE", "aws_secret_access_key": "x"}
    return boto3.client("sts", endpoint_url=url, region_name="us-east-1", **creds)


def jwt(claims):
    b = lambda d: base64.urlsafe_b64encode(json.dumps(d).encode()).decode().rstrip("=")
    return f"{b({'alg': 'none'})}.{b(claims)}."


def test_assume_role_credentials_identify_as_role(mcle):
    r = client(mcle).assume_role(RoleArn="arn:aws:iam::111122223333:role/app/deployer",
                                 RoleSessionName="ci", DurationSeconds=900)
    c = r["Credentials"]
    assert r["AssumedRoleUser"]["Arn"] == "arn:aws:sts::111122223333:assumed-role/deployer/ci"
    assert c["AccessKeyId"].startswith("ASIA") and c["SessionToken"]
    who = client(mcle, aws_access_key_id=c["AccessKeyId"], aws_secret_access_key=c["SecretAccessKey"],
                 aws_session_token=c["SessionToken"]).get_caller_identity()
    assert who["Arn"] == r["AssumedRoleUser"]["Arn"]
    assert who["Account"] == "111122223333"
    assert who["UserId"] == r["AssumedRoleUser"]["AssumedRoleId"]


def test_caller_identity_and_session_token(mcle):
    assert client(mcle).get_caller_identity()["Arn"] == "arn:aws:iam::000000000000:root"
    c = client(mcle).get_session_token()["Credentials"]
    who = client(mcle, aws_access_key_id=c["AccessKeyId"], aws_secret_access_key=c["SecretAccessKey"],
                 aws_session_token=c["SessionToken"]).get_caller_identity()
    assert who["Arn"] == "arn:aws:iam::000000000000:root"


def test_web_identity_from_ci_oidc_token(mcle):
    token = jwt({"iss": "https://token.actions.githubusercontent.com", "sub": "repo:o/r:ref:refs/heads/main",
                 "aud": "sts.amazonaws.com"})
    r = client(mcle).assume_role_with_web_identity(
        RoleArn="arn:aws:iam::111122223333:role/gha", RoleSessionName="gha", WebIdentityToken=token)
    assert r["SubjectFromWebIdentityToken"] == "repo:o/r:ref:refs/heads/main"
    assert r["Provider"] == "https://token.actions.githubusercontent.com"
    assert r["Audience"] == "sts.amazonaws.com"
    with pytest.raises(ClientError) as e:
        client(mcle).assume_role_with_web_identity(
            RoleArn="arn:aws:iam::111122223333:role/gha", RoleSessionName="gha", WebIdentityToken="not-a-jwt-token")
    assert e.value.response["Error"]["Code"] == "InvalidIdentityToken"


def test_invalid_role_arn_is_validation_error(mcle):
    with pytest.raises(ClientError) as e:
        client(mcle).assume_role(RoleArn="arn:aws:s3:::not-a-role-arn", RoleSessionName="ci")
    assert e.value.response["Error"]["Code"] == "ValidationError"
    assert e.value.response["ResponseMetadata"]["HTTPStatusCode"] == 400


def test_default_credential_chain_uses_instance_metadata(mcle):
    # A clean environment: no keys, no config files; only the metadata endpoint is set.
    env = {"PATH": os.environ.get("PATH", ""), "HOME": "/nonexistent", "AWS_DEFAULT_REGION": "us-east-1",
           "AWS_EC2_METADATA_SERVICE_ENDPOINT": mcle, "AWS_ENDPOINT_URL": mcle}
    code = ("import boto3; s=boto3.Session(); c=s.get_credentials(); "
            "print(c.method); print(s.client('sts').get_caller_identity()['Arn'])")
    out = subprocess.run([sys.executable, "-c", code], env=env, capture_output=True, text=True, check=True)
    method, arn = out.stdout.split()
    assert method == "iam-role"
    assert arn == "arn:aws:sts::000000000000:assumed-role/mcle-instance-role/i-0mcle00000000000"


@pytest.fixture
def fresh_mcle():
    """An emulator of its own, so that the request log holds only this test's calls."""
    yield from start()


def test_instance_metadata_with_botocore(fresh_mcle):
    env = {"AWS_EC2_METADATA_SERVICE_ENDPOINT": fresh_mcle}
    imds = IMDSFetcher(base_url=fresh_mcle, env=env)
    token = imds._fetch_metadata_token()

    # botocore has no public getter for these paths; its IMDS client makes the requests.
    def get(path):
        r = imds._get_request(path, imds._default_retry, token)
        assert r.status_code == 200
        return r.text

    assert InstanceMetadataRegionFetcher(base_url=fresh_mcle, env=env).retrieve_region() == "us-east-1"
    instance = get("latest/meta-data/instance-id")
    region = get("latest/meta-data/placement/region")
    zone = get("latest/meta-data/placement/availability-zone/")
    assert instance == "i-0mcle00000000000"
    assert region == "us-east-1"
    assert zone == region + "a"

    creds = InstanceMetadataFetcher(base_url=fresh_mcle, env=env).retrieve_iam_role_credentials()
    who = client(fresh_mcle, aws_access_key_id=creds["access_key"], aws_secret_access_key=creds["secret_key"],
                 aws_session_token=creds["token"]).get_caller_identity()
    assert who["Arn"] == f"arn:aws:sts::{who['Account']}:assumed-role/{creds['role_name']}/{instance}"

    info = json.loads(get("latest/meta-data/iam/info"))
    assert info["Code"] == "Success"
    assert info["InstanceProfileArn"] == f"arn:aws:iam::{who['Account']}:instance-profile/{creds['role_name']}"
    assert info["InstanceProfileId"].startswith("AIPA")

    doc = json.loads(get("latest/dynamic/instance-identity/document"))
    assert (doc["accountId"], doc["instanceId"]) == (who["Account"], instance)
    assert (doc["region"], doc["availabilityZone"]) == (region, zone)
    assert doc["instanceType"] and doc["imageId"].startswith("ami-")

    log = requests.get(f"{fresh_mcle}/_mcle/requests").json()
    assert {e["op"] for e in log if e["service"] == "imds" and e["status"] == 200} >= {
        "PutToken", "GetAvailabilityZone", "GetInstanceId", "GetRegion", "GetIamInfo", "GetIdentityDocument"}
