# verifies(L2): aws/iam: CreateRole, GetRole, ListRoles, UpdateRole, DeleteRole, CreateUser, GetUser, ListUsers, DeleteUser
# verifies(L2): aws/iam: CreatePolicy, GetPolicy, ListPolicies, DeletePolicy, GetPolicyVersion
# verifies(L2): aws/iam: AttachRolePolicy, DetachRolePolicy, ListAttachedRolePolicies, PutRolePolicy, GetRolePolicy, DeleteRolePolicy, ListRolePolicies
# verifies(L2): aws/iam: AttachUserPolicy, DetachUserPolicy, ListAttachedUserPolicies, PutUserPolicy, GetUserPolicy, DeleteUserPolicy, ListUserPolicies
# verifies(L2): aws/iam: CreateAccessKey, ListAccessKeys, DeleteAccessKey
import json

import boto3
import pytest
import requests
from botocore.exceptions import ClientError

from conftest import start

TRUST = json.dumps({"Version": "2012-10-17", "Statement": [
    {"Effect": "Allow", "Principal": {"Service": "lambda.amazonaws.com"}, "Action": "sts:AssumeRole"}]})
READ_APP = json.dumps({"Version": "2012-10-17", "Statement": [
    {"Effect": "Allow", "Action": ["secretsmanager:Describe*", "secretsmanager:CreateSecret"], "Resource": "*"},
    {"Effect": "Deny", "Action": "secretsmanager:DeleteSecret", "Resource": "*"}]})


def client(url, name, **creds):
    creds = creds or {"aws_access_key_id": "test", "aws_secret_access_key": "test"}
    return boto3.client(name, endpoint_url=url, region_name="us-east-1", **creds)


def test_roles_users_policies(sandbox):
    url, sb = sandbox
    iam = client(url, "iam", aws_access_key_id=sb["access_key"], aws_secret_access_key="x")
    role = iam.create_role(RoleName="app", AssumeRolePolicyDocument=TRUST, Description="d")["Role"]
    assert role["Arn"] == "arn:aws:iam::000000000000:role/app" and role["RoleId"].startswith("AROA")
    assert iam.get_role(RoleName="app")["Role"]["AssumeRolePolicyDocument"]["Statement"][0]["Action"] == "sts:AssumeRole"
    iam.update_role(RoleName="app", Description="d2")
    assert iam.get_role(RoleName="app")["Role"]["Description"] == "d2"
    assert [r["RoleName"] for r in iam.list_roles()["Roles"]] == ["app"]

    pol = iam.create_policy(PolicyName="read-app", PolicyDocument=READ_APP)["Policy"]
    assert pol["Arn"] == "arn:aws:iam::000000000000:policy/read-app" and pol["DefaultVersionId"] == "v1"
    iam.attach_role_policy(RoleName="app", PolicyArn=pol["Arn"])
    iam.attach_role_policy(RoleName="app", PolicyArn="arn:aws:iam::aws:policy/ReadOnlyAccess")
    assert iam.get_policy(PolicyArn=pol["Arn"])["Policy"]["AttachmentCount"] == 1
    assert {p["PolicyName"] for p in iam.list_attached_role_policies(RoleName="app")["AttachedPolicies"]} == {"read-app", "ReadOnlyAccess"}
    doc = iam.get_policy_version(PolicyArn=pol["Arn"], VersionId="v1")["PolicyVersion"]["Document"]
    assert doc["Statement"][1]["Effect"] == "Deny"

    iam.put_role_policy(RoleName="app", PolicyName="inline", PolicyDocument=READ_APP)
    assert iam.list_role_policies(RoleName="app")["PolicyNames"] == ["inline"]
    assert iam.get_role_policy(RoleName="app", PolicyName="inline")["PolicyDocument"]["Version"] == "2012-10-17"
    iam.delete_role_policy(RoleName="app", PolicyName="inline")
    iam.detach_role_policy(RoleName="app", PolicyArn=pol["Arn"])
    assert iam.get_policy(PolicyArn=pol["Arn"])["Policy"]["AttachmentCount"] == 0
    with pytest.raises(ClientError) as e:
        iam.attach_role_policy(RoleName="app", PolicyArn="arn:aws:iam::000000000000:policy/missing")
    assert e.value.response["Error"]["Code"] == "NoSuchEntity"

    user = iam.create_user(UserName="dev")["User"]
    assert user["Arn"] == "arn:aws:iam::000000000000:user/dev"
    iam.put_user_policy(UserName="dev", PolicyName="p", PolicyDocument=READ_APP)
    assert iam.get_user_policy(UserName="dev", PolicyName="p")["PolicyName"] == "p"
    assert iam.list_user_policies(UserName="dev")["PolicyNames"] == ["p"]
    iam.attach_user_policy(UserName="dev", PolicyArn=pol["Arn"])
    assert len(iam.list_attached_user_policies(UserName="dev")["AttachedPolicies"]) == 1
    iam.detach_user_policy(UserName="dev", PolicyArn=pol["Arn"])
    iam.delete_user_policy(UserName="dev", PolicyName="p")
    key = iam.create_access_key(UserName="dev")["AccessKey"]
    assert key["AccessKeyId"].startswith("AKIA")
    assert [k["AccessKeyId"] for k in iam.list_access_keys(UserName="dev")["AccessKeyMetadata"]] == [key["AccessKeyId"]]
    iam.delete_access_key(UserName="dev", AccessKeyId=key["AccessKeyId"])
    assert iam.get_user(UserName="dev")["User"]["UserName"] == "dev"
    assert [u["UserName"] for u in iam.list_users()["Users"]] == ["dev"]

    iam.delete_user(UserName="dev")
    iam.delete_policy(PolicyArn=pol["Arn"])
    assert iam.list_policies()["Policies"] == []
    iam.delete_role(RoleName="app")
    with pytest.raises(ClientError) as e:
        iam.get_role(RoleName="app")
    assert e.value.response["Error"]["Code"] == "NoSuchEntity"


def least_privilege(url):
    """A user with READ_APP attached; returns its Secrets Manager client."""
    iam = client(url, "iam")
    iam.create_user(UserName="ci")
    iam.put_user_policy(UserName="ci", PolicyName="p", PolicyDocument=READ_APP)
    key = iam.create_access_key(UserName="ci")["AccessKey"]
    return client(url, "secretsmanager", aws_access_key_id=key["AccessKeyId"],
                  aws_secret_access_key=key["SecretAccessKey"])


def test_audit_mode_records_would_deny(mcle):
    sm = least_privilege(mcle)
    created = sm.create_secret(Name="audited", SecretString="x")
    deleted = sm.delete_secret(SecretId="audited")
    explain = lambda r: requests.get(f"{mcle}/_mcle/iam/explain",
                                     params={"request_id": r["ResponseMetadata"]["RequestId"]}).json()
    assert explain(created)["outcome"]["label"] == "allow"
    denied = explain(deleted)["outcome"]
    assert denied["label"] == "would-deny" and denied["decision"]["reason"] == "explicit deny"
    assert explain(deleted)["request"]["principal"]["id"] == "arn:aws:iam::000000000000:user/ci"


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_enforce_mode_blocks(enforcing):
    sm = least_privilege(enforcing)
    sm.create_secret(Name="s", SecretString="x")
    with pytest.raises(ClientError) as e:
        sm.delete_secret(SecretId="s")
    assert e.value.response["Error"]["Code"] == "AccessDeniedException"
    with pytest.raises(ClientError) as e:
        sm.get_secret_value(SecretId="s")
    assert e.value.response["Error"]["Code"] == "AccessDeniedException"
