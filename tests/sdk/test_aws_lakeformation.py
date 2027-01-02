# verifies(L2): aws/lakeformation: GetDataLakeSettings, PutDataLakeSettings, RegisterResource, UpdateResource
# verifies(L2): aws/lakeformation: DescribeResource, ListResources, DeregisterResource, GrantPermissions
# verifies(L2): aws/lakeformation: RevokePermissions, BatchGrantPermissions, BatchRevokePermissions, ListPermissions
"""Lake Formation over boto3."""
import pytest
from botocore.exceptions import ClientError

from test_aws_iam_resources import client

ROLE = "arn:aws:iam::000000000000:role/lake"
WHO = {"DataLakePrincipalIdentifier": ROLE}


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_settings_and_resources(mcle):
    lf = client(mcle, "lakeformation")
    before = lf.get_data_lake_settings()["DataLakeSettings"]
    assert before["CreateDatabaseDefaultPermissions"][0]["Permissions"] == ["ALL"]
    lf.put_data_lake_settings(DataLakeSettings={"DataLakeAdmins": [WHO]})
    after = lf.get_data_lake_settings()["DataLakeSettings"]
    assert after["DataLakeAdmins"] == [WHO] and not after.get("CreateDatabaseDefaultPermissions")

    arn = "arn:aws:s3:::lake-bucket"
    assert code(lf.register_resource, ResourceArn=arn) == "InvalidInputException"
    lf.register_resource(ResourceArn=arn, UseServiceLinkedRole=True)
    assert code(lf.register_resource, ResourceArn=arn, RoleArn=ROLE) == "AlreadyExistsException"
    lf.update_resource(ResourceArn=arn, RoleArn=ROLE)
    assert lf.describe_resource(ResourceArn=arn)["ResourceInfo"]["RoleArn"] == ROLE
    listed = lf.list_resources(FilterConditionList=[
        {"Field": "ROLE_ARN", "ComparisonOperator": "EQ", "StringValueList": [ROLE]}])
    assert [r["ResourceArn"] for r in listed["ResourceInfoList"]] == [arn]
    lf.deregister_resource(ResourceArn=arn)
    assert code(lf.describe_resource, ResourceArn=arn) == "EntityNotFoundException"


def test_grants(mcle):
    lf = client(mcle, "lakeformation")
    database = {"Database": {"Name": "sales"}}
    table = {"Table": {"DatabaseName": "sales", "Name": "orders"}}
    columns = {"TableWithColumns": {"DatabaseName": "sales", "Name": "orders", "ColumnNames": ["id"]}}
    lf.grant_permissions(Principal=WHO, Resource=database, Permissions=["CREATE_TABLE"])
    lf.grant_permissions(Principal=WHO, Resource=database, Permissions=["ALTER"],
                         PermissionsWithGrantOption=["ALTER"])
    got = lf.list_permissions(Principal=WHO, Resource=database)["PrincipalResourcePermissions"]
    assert sorted(got[0]["Permissions"]) == ["ALTER", "CREATE_TABLE"]
    assert got[0]["PermissionsWithGrantOption"] == ["ALTER"]
    assert code(lf.grant_permissions, Principal=WHO, Resource=database,
                Permissions=["SELECT"]) == "InvalidInputException"

    out = lf.batch_grant_permissions(Entries=[
        {"Id": "1", "Principal": WHO, "Resource": columns, "Permissions": ["SELECT"]},
        {"Id": "2", "Principal": WHO, "Resource": table, "Permissions": ["CREATE_TABLE"]}])
    assert [f["RequestEntry"]["Id"] for f in out["Failures"]] == ["2"]
    assert len(lf.list_permissions(Resource=table)["PrincipalResourcePermissions"]) == 1
    assert len(lf.list_permissions(ResourceType="DATABASE")["PrincipalResourcePermissions"]) == 1
    first = lf.list_permissions(MaxResults=1)
    assert len(lf.list_permissions(MaxResults=1, NextToken=first["NextToken"])["PrincipalResourcePermissions"]) == 1

    lf.batch_revoke_permissions(Entries=[
        {"Id": "1", "Principal": WHO, "Resource": columns, "Permissions": ["SELECT"]}])
    lf.revoke_permissions(Principal=WHO, Resource=database, Permissions=["ALTER", "CREATE_TABLE"])
    assert lf.list_permissions()["PrincipalResourcePermissions"] == []
    assert code(lf.revoke_permissions, Principal=WHO, Resource=database,
                Permissions=["ALTER"]) == "InvalidInputException"


def test_revoking_twice_says_nothing_was_revoked(mcle):
    lf = client(mcle, "lakeformation")
    grant = {"Principal": {"DataLakePrincipalIdentifier": "arn:aws:iam::000000000000:role/twice"},
             "Permissions": ["DESCRIBE"], "Resource": {"Database": {"Name": "twice"}}}
    lf.grant_permissions(**grant)
    lf.revoke_permissions(**grant)
    with pytest.raises(ClientError, match="No permissions revoked. Grantee has no permissions"):
        lf.revoke_permissions(**grant)
