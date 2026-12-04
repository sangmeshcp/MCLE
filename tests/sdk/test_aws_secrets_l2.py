# verifies(L2): aws/secretsmanager: CreateSecret, DescribeSecret, ListSecrets, UpdateSecret, DeleteSecret, RestoreSecret
# verifies(L2): aws/secretsmanager: GetSecretValue, PutSecretValue, ListSecretVersionIds, UpdateSecretVersionStage
import boto3
import pytest
from botocore.exceptions import ClientError

T = ["11111111-1111-1111-1111-11111111111" + str(i) for i in range(4)]


@pytest.fixture
def sm(sandbox):
    url, sb = sandbox
    return boto3.client("secretsmanager", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(fn, **kw):
    with pytest.raises(ClientError) as e:
        fn(**kw)
    return e.value.response["Error"]["Code"]


def test_versions_rotate_and_deprecate(sm):
    sm.create_secret(Name="rot", SecretString="v0", ClientRequestToken=T[0])
    sm.put_secret_value(SecretId="rot", SecretString="v1", ClientRequestToken=T[1])
    updated = sm.update_secret(SecretId="rot", SecretString="v2", ClientRequestToken=T[2])
    assert updated["VersionId"] == T[2]
    assert sm.get_secret_value(SecretId="rot")["SecretString"] == "v2"
    assert sm.get_secret_value(SecretId="rot", VersionStage="AWSPREVIOUS")["SecretString"] == "v1"

    # The oldest version lost its labels: deprecated, listed only on request, still readable by id.
    listed = {v["VersionId"] for v in sm.list_secret_version_ids(SecretId="rot")["Versions"]}
    assert listed == {T[1], T[2]}
    every = {v["VersionId"] for v in sm.list_secret_version_ids(SecretId="rot", IncludeDeprecated=True)["Versions"]}
    assert every == set(T[:3])
    assert sm.get_secret_value(SecretId="rot", VersionId=T[0])["SecretString"] == "v0"
    assert code(sm.get_secret_value, SecretId="rot", VersionId=T[0], VersionStage="AWSCURRENT") == "ResourceNotFoundException"

    # Retrying a token is idempotent; reusing it for another value is not.
    assert sm.put_secret_value(SecretId="rot", SecretString="v2", ClientRequestToken=T[2])["VersionId"] == T[2]
    assert code(sm.put_secret_value, SecretId="rot", SecretString="other", ClientRequestToken=T[2]) == "ResourceExistsException"

    # A pending version, promoted by moving AWSCURRENT from its holder.
    sm.put_secret_value(SecretId="rot", SecretString="v3", ClientRequestToken=T[3], VersionStages=["AWSPENDING"])
    assert sm.get_secret_value(SecretId="rot")["SecretString"] == "v2"
    assert code(sm.update_secret_version_stage, SecretId="rot", VersionStage="AWSCURRENT", MoveToVersionId=T[3]) == "InvalidParameterException"
    assert code(sm.update_secret_version_stage, SecretId="rot", VersionStage="AWSCURRENT", RemoveFromVersionId=T[1], MoveToVersionId=T[3]) == "InvalidParameterException"
    sm.update_secret_version_stage(SecretId="rot", VersionStage="AWSCURRENT", RemoveFromVersionId=T[2], MoveToVersionId=T[3])
    assert sm.describe_secret(SecretId="rot")["VersionIdsToStages"] == {T[2]: ["AWSPREVIOUS"], T[3]: ["AWSPENDING", "AWSCURRENT"]}
    sm.update_secret_version_stage(SecretId="rot", VersionStage="AWSPENDING", RemoveFromVersionId=T[3])
    assert sm.get_secret_value(SecretId="rot")["VersionStages"] == ["AWSCURRENT"]


def test_scheduled_deletion_and_restore(sm):
    sm.create_secret(Name="del", SecretString="x")
    assert code(sm.delete_secret, SecretId="del", RecoveryWindowInDays=3) == "InvalidParameterException"
    assert code(sm.delete_secret, SecretId="del", RecoveryWindowInDays=7, ForceDeleteWithoutRecovery=True) == "InvalidParameterException"
    d = sm.delete_secret(SecretId="del", RecoveryWindowInDays=7)
    desc = sm.describe_secret(SecretId="del")
    assert (d["DeletionDate"] - desc["DeletedDate"]).days == 7

    assert code(sm.get_secret_value, SecretId="del") == "InvalidRequestException"
    assert code(sm.put_secret_value, SecretId="del", SecretString="y") == "InvalidRequestException"
    assert code(sm.update_secret, SecretId="del", Description="z") == "InvalidRequestException"
    assert code(sm.create_secret, Name="del") == "InvalidRequestException"
    assert code(sm.delete_secret, SecretId="del") == "InvalidRequestException"
    assert "del" not in [s["Name"] for s in sm.list_secrets()["SecretList"]]
    planned = sm.list_secrets(IncludePlannedDeletion=True)["SecretList"]
    assert [s["DeletedDate"] for s in planned if s["Name"] == "del"]

    sm.restore_secret(SecretId="del")
    assert "DeletedDate" not in sm.describe_secret(SecretId="del")
    assert sm.get_secret_value(SecretId="del")["SecretString"] == "x"

    sm.delete_secret(SecretId="del")
    sm.delete_secret(SecretId="del", ForceDeleteWithoutRecovery=True)
    assert code(sm.describe_secret, SecretId="del") == "ResourceNotFoundException"
    sm.create_secret(Name="del", SecretString="new")
    assert sm.get_secret_value(SecretId="del")["SecretString"] == "new"
