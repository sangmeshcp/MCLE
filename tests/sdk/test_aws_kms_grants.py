# verifies(L2): aws/kms: CreateGrant, ListGrants, ListRetirableGrants, RevokeGrant, RetireGrant
import json

import pytest
from botocore.exceptions import ClientError

from conftest import start
from test_aws_cloudformation import client, code

USER = "arn:aws:iam::000000000000:user/u"


def test_grants(sandbox):
    url, sb = sandbox
    kms = client(url, "kms", sb["access_key"])
    key = kms.create_key()["KeyMetadata"]
    made = kms.create_grant(KeyId=key["KeyId"], GranteePrincipal=USER, Operations=["Encrypt"],
                            RetiringPrincipal=USER, Name="n")
    assert kms.create_grant(KeyId=key["KeyId"], GranteePrincipal=USER, Operations=["Encrypt"],
                            RetiringPrincipal=USER, Name="n")["GrantId"] == made["GrantId"]
    listed = kms.list_grants(KeyId=key["KeyId"])["Grants"]
    assert [(g["GrantId"], g["KeyId"]) for g in listed] == [(made["GrantId"], key["Arn"])]
    assert kms.list_retirable_grants(RetiringPrincipal=USER)["Grants"][0]["GrantId"] == made["GrantId"]
    with pytest.raises(ClientError) as e:
        kms.create_grant(KeyId=key["KeyId"], GranteePrincipal=USER, Operations=["Encrypt"],
                         Constraints={"EncryptionContextEquals": {"a": "b"}})
    assert code(e) == "ValidationException"
    kms.retire_grant(GrantToken=made["GrantToken"])
    assert kms.list_grants(KeyId=key["KeyId"])["Grants"] == []
    with pytest.raises(ClientError) as e:
        kms.revoke_grant(KeyId=key["KeyId"], GrantId=made["GrantId"])
    assert code(e) == "NotFoundException"


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_a_grant_allows_its_grantee(enforcing):
    admin = client(enforcing, "kms")
    key = admin.create_key()["KeyMetadata"]["KeyId"]
    iam = client(enforcing, "iam")
    iam.create_user(UserName="u")
    access = iam.create_access_key(UserName="u")["AccessKey"]
    user = client(enforcing, "kms", access["AccessKeyId"], access["SecretAccessKey"])
    with pytest.raises(ClientError) as e:
        user.encrypt(KeyId=key, Plaintext=b"x")
    assert code(e) == "AccessDeniedException"
    grant = admin.create_grant(KeyId=key, GranteePrincipal=USER, Operations=["Encrypt"])["GrantId"]
    blob = user.encrypt(KeyId=key, Plaintext=b"x")["CiphertextBlob"]
    with pytest.raises(ClientError) as e:
        user.decrypt(KeyId=key, CiphertextBlob=blob)
    assert code(e) == "AccessDeniedException"
    iam.put_user_policy(UserName="u", PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [{"Effect": "Deny", "Action": "kms:Encrypt", "Resource": "*"}]}))
    with pytest.raises(ClientError):
        user.encrypt(KeyId=key, Plaintext=b"x")
    iam.delete_user_policy(UserName="u", PolicyName="p")
    admin.revoke_grant(KeyId=key, GrantId=grant)
    with pytest.raises(ClientError):
        user.encrypt(KeyId=key, Plaintext=b"x")


def test_a_grant_stays_within_a_permissions_boundary(enforcing):
    admin = client(enforcing, "kms")
    key = admin.create_key()["KeyMetadata"]["KeyId"]
    iam = client(enforcing, "iam")
    boundary = iam.create_policy(PolicyName="only-s3", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "s3:*", "Resource": "*"}]}))
    arn = iam.create_user(UserName="bounded", PermissionsBoundary=boundary["Policy"]["Arn"])["User"]["Arn"]
    access = iam.create_access_key(UserName="bounded")["AccessKey"]
    user = client(enforcing, "kms", access["AccessKeyId"], access["SecretAccessKey"])
    admin.create_grant(KeyId=key, GranteePrincipal=arn, Operations=["Encrypt"])
    with pytest.raises(ClientError) as e:
        user.encrypt(KeyId=key, Plaintext=b"x")
    assert code(e) == "AccessDeniedException"
    iam.delete_user_permissions_boundary(UserName="bounded")
    assert user.encrypt(KeyId=key, Plaintext=b"x")["CiphertextBlob"]
