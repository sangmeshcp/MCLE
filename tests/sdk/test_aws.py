# verifies(L1): aws/secretsmanager: CreateSecret, DescribeSecret, ListSecrets, UpdateSecret, DeleteSecret
# verifies(L1): aws/secretsmanager: GetSecretValue, PutSecretValue, ListSecretVersionIds, UpdateSecretVersionStage
import boto3
import pytest


@pytest.fixture
def sm(sandbox):
    url, sb = sandbox
    return boto3.client(
        "secretsmanager",
        endpoint_url=url,
        region_name="us-east-1",
        aws_access_key_id=sb["access_key"],
        aws_secret_access_key="test",
    )


def test_secret_lifecycle(sm):
    created = sm.create_secret(Name="db/pass", SecretString="x", Description="d", Tags=[{"Key": "a", "Value": "b"}])
    assert created["ARN"].startswith("arn:aws:secretsmanager:us-east-1:000000000000:secret:db/pass-")
    assert created["Name"] == "db/pass"

    desc = sm.describe_secret(SecretId="db/pass")
    assert desc["Description"] == "d"
    assert desc["Tags"] == [{"Key": "a", "Value": "b"}]
    assert "SecretString" not in desc
    assert sm.describe_secret(SecretId=created["ARN"])["Name"] == "db/pass"

    sm.update_secret(SecretId="db/pass", Description="d2")
    assert sm.describe_secret(SecretId="db/pass")["Description"] == "d2"
    assert [s["Name"] for s in sm.list_secrets()["SecretList"]] == ["db/pass"]

    with pytest.raises(sm.exceptions.ResourceExistsException):
        sm.create_secret(Name="db/pass")

    deleted = sm.delete_secret(SecretId="db/pass", ForceDeleteWithoutRecovery=True)
    assert "DeletionDate" in deleted
    with pytest.raises(sm.exceptions.ResourceNotFoundException):
        sm.describe_secret(SecretId="db/pass")


def test_sandboxes_are_isolated(sm, mcle):
    sm.create_secret(Name="only-here")
    other = boto3.client("secretsmanager", endpoint_url=mcle, region_name="us-east-1",
                         aws_access_key_id="test", aws_secret_access_key="test")
    assert all(s["Name"] != "only-here" for s in other.list_secrets()["SecretList"])


def test_unimplemented_op_is_loud(mcle):
    kms = boto3.client("kms", endpoint_url=mcle, region_name="us-east-1",
                       aws_access_key_id="test", aws_secret_access_key="test")
    with pytest.raises(Exception) as e:
        kms.connect_custom_key_store(CustomKeyStoreId="cks-1234567890abcdef0")
    assert "NotImplemented" in str(e.value)


T2 = "00000000-0000-0000-0000-000000000002"


def test_secret_versions_and_stages(sm):
    first = sm.create_secret(Name="versioned", SecretString="v1")
    assert first["VersionId"]
    assert sm.get_secret_value(SecretId="versioned")["SecretString"] == "v1"
    second = sm.put_secret_value(SecretId=first["ARN"], SecretString="v2", ClientRequestToken=T2)
    assert second["VersionId"] == T2 and second["VersionStages"] == ["AWSCURRENT"]
    assert sm.get_secret_value(SecretId="versioned")["SecretString"] == "v2"
    assert sm.get_secret_value(SecretId="versioned", VersionStage="AWSPREVIOUS")["SecretString"] == "v1"
    assert sm.get_secret_value(SecretId="versioned", VersionId=first["VersionId"])["VersionStages"] == ["AWSPREVIOUS"]
    assert sm.describe_secret(SecretId="versioned")["VersionIdsToStages"] == {first["VersionId"]: ["AWSPREVIOUS"], T2: ["AWSCURRENT"]}
    assert len(sm.list_secret_version_ids(SecretId="versioned")["Versions"]) == 2
    sm.update_secret_version_stage(SecretId="versioned", VersionStage="AWSCURRENT", RemoveFromVersionId=T2, MoveToVersionId=first["VersionId"])
    assert sm.get_secret_value(SecretId="versioned")["SecretString"] == "v1"
    assert sm.put_secret_value(SecretId="versioned", SecretString="v2", ClientRequestToken=T2)["VersionId"] == T2
