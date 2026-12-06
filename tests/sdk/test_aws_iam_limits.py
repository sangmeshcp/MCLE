# verifies(L2): aws/iam: PutUserPermissionsBoundary, DeleteUserPermissionsBoundary, PutRolePermissionsBoundary, DeleteRolePermissionsBoundary
# verifies(L2): aws/organizations: CreateOrganization, DescribeOrganization, DeleteOrganization, ListRoots, EnablePolicyType, DisablePolicyType
# verifies(L2): aws/organizations: CreatePolicy, DescribePolicy, UpdatePolicy, DeletePolicy, ListPolicies, AttachPolicy, DetachPolicy, ListPoliciesForTarget, ListTargetsForPolicy
# verifies(L2): aws/organizations: CreateOrganizationalUnit, DescribeOrganizationalUnit, UpdateOrganizationalUnit, DeleteOrganizationalUnit, ListOrganizationalUnitsForParent
# verifies(L2): aws/organizations: ListAccountsForParent, ListChildren, ListParents, CreateAccount, DescribeCreateAccountStatus, ListCreateAccountStatus, DescribeAccount, ListAccounts
# verifies(L2): aws/organizations: MoveAccount, RemoveAccountFromOrganization, CloseAccount, ListAWSServiceAccessForOrganization, EnableAWSServiceAccess, DisableAWSServiceAccess
# verifies(L2): aws/organizations: ListTagsForResource, TagResource, UntagResource
import json

import boto3
import pytest
from botocore.exceptions import ClientError

from conftest import start

ACCOUNT = "000000000000"


@pytest.fixture(scope="module")
def url():
    yield from start({"MCLE_IAM": "enforce"})


def client(url, name, **creds):
    creds = creds or {"aws_access_key_id": "test", "aws_secret_access_key": "test"}
    return boto3.client(name, endpoint_url=url, region_name="us-east-1", **creds)


def allow(*actions, **condition):
    stmt = {"Effect": "Allow", "Action": list(actions), "Resource": "*"}
    if condition:
        stmt["Condition"] = condition
    return json.dumps({"Version": "2012-10-17", "Statement": [stmt]})


def denied(call):
    with pytest.raises(ClientError) as e:
        call()
    return e.value.response["Error"]["Message"]


def assume(url, role_arn, **kw):
    c = client(url, "sts").assume_role(RoleArn=role_arn, RoleSessionName="test-session", **kw)["Credentials"]
    return {"aws_access_key_id": c["AccessKeyId"], "aws_secret_access_key": c["SecretAccessKey"],
            "aws_session_token": c["SessionToken"]}


def test_permissions_boundary_caps_identity_policies(url):
    iam = client(url, "iam")
    boundary = iam.create_policy(PolicyName="only-sqs", PolicyDocument=allow("sqs:*"))["Policy"]["Arn"]
    iam.create_user(UserName="bounded", PermissionsBoundary=boundary)
    assert iam.get_user(UserName="bounded")["User"]["PermissionsBoundary"] == {
        "PermissionsBoundaryType": "Policy", "PermissionsBoundaryArn": boundary}
    iam.put_user_policy(UserName="bounded", PolicyName="p", PolicyDocument=allow("sqs:*", "sns:*"))
    k = iam.create_access_key(UserName="bounded")["AccessKey"]
    creds = {"aws_access_key_id": k["AccessKeyId"], "aws_secret_access_key": k["SecretAccessKey"]}

    client(url, "sqs", **creds).list_queues()
    assert denied(lambda: client(url, "sns", **creds).list_topics()).endswith(
        "because no permissions boundary allows the sns:ListTopics action")
    iam.delete_user_permissions_boundary(UserName="bounded")
    assert "PermissionsBoundary" not in iam.get_user(UserName="bounded")["User"]
    client(url, "sns", **creds).list_topics()
    iam.put_user_permissions_boundary(UserName="bounded", PermissionsBoundary=boundary)
    with pytest.raises(ClientError):
        client(url, "sns", **creds).list_topics()
    with pytest.raises(ClientError) as e:
        iam.put_user_permissions_boundary(UserName="bounded", PermissionsBoundary=f"arn:aws:iam::{ACCOUNT}:policy/nope")
    assert e.value.response["Error"]["Code"] == "NoSuchEntity"

    iam.create_role(RoleName="capped", AssumeRolePolicyDocument="{}")
    iam.attach_role_policy(RoleName="capped", PolicyArn="arn:aws:iam::aws:policy/AdministratorAccess")
    iam.put_role_permissions_boundary(RoleName="capped", PermissionsBoundary=boundary)
    assert iam.get_role(RoleName="capped")["Role"]["PermissionsBoundary"]["PermissionsBoundaryArn"] == boundary
    role = assume(url, f"arn:aws:iam::{ACCOUNT}:role/capped")
    client(url, "sqs", **role).list_queues()
    with pytest.raises(ClientError):
        client(url, "sns", **role).list_topics()
    iam.delete_role_permissions_boundary(RoleName="capped")
    client(url, "sns", **role).list_topics()


def test_session_policies_and_tags(url):
    iam = client(url, "iam")
    iam.create_role(RoleName="app", AssumeRolePolicyDocument="{}")
    iam.attach_role_policy(RoleName="app", PolicyArn="arn:aws:iam::aws:policy/AdministratorAccess")
    arn = f"arn:aws:iam::{ACCOUNT}:role/app"

    scoped = assume(url, arn, Policy=allow("sqs:ListQueues"))
    client(url, "sqs", **scoped).list_queues()
    assert denied(lambda: client(url, "sns", **scoped).list_topics()).endswith(
        "because no session policy allows the sns:ListTopics action")
    sns_only = iam.create_policy(PolicyName="sns-read", PolicyDocument=allow("sns:List*"))["Policy"]["Arn"]
    managed = assume(url, arn, PolicyArns=[{"arn": sns_only}])
    client(url, "sns", **managed).list_topics()
    with pytest.raises(ClientError):
        client(url, "sqs", **managed).list_queues()

    iam.create_role(RoleName="tagged", AssumeRolePolicyDocument="{}")
    iam.put_role_policy(RoleName="tagged", PolicyName="p", PolicyDocument=allow(
        "sqs:ListQueues", StringEquals={"aws:PrincipalTag/team": "red"}))
    tarn = f"arn:aws:iam::{ACCOUNT}:role/tagged"
    client(url, "sqs", **assume(url, tarn, Tags=[{"Key": "team", "Value": "red"}])).list_queues()
    with pytest.raises(ClientError):
        client(url, "sqs", **assume(url, tarn, Tags=[{"Key": "team", "Value": "blue"}])).list_queues()


def test_service_control_policies(url):
    org = client(url, "organizations")
    with pytest.raises(ClientError) as e:
        org.describe_organization()
    assert e.value.response["Error"]["Code"] == "AWSOrganizationsNotInUseException"
    o = org.create_organization(FeatureSet="ALL")["Organization"]
    assert o["MasterAccountId"] == ACCOUNT and o["Id"].startswith("o-")
    assert org.describe_organization()["Organization"]["Id"] == o["Id"]
    root = org.list_roots()["Roots"][0]
    org.enable_policy_type(RootId=root["Id"], PolicyType="SERVICE_CONTROL_POLICY")
    with pytest.raises(ClientError) as e:
        org.enable_policy_type(RootId=root["Id"], PolicyType="SERVICE_CONTROL_POLICY")
    assert e.value.response["Error"]["Code"] == "PolicyTypeAlreadyEnabledException"

    status = org.create_account(Email="dev@example.com", AccountName="dev")["CreateAccountStatus"]
    assert org.describe_create_account_status(CreateAccountRequestId=status["Id"])["CreateAccountStatus"]["State"] == "SUCCEEDED"
    assert [s["Id"] for s in org.list_create_account_status()["CreateAccountStatuses"]] == [status["Id"]]
    member = status["AccountId"]
    assert org.describe_account(AccountId=member)["Account"]["Name"] == "dev"
    assert {a["Id"] for a in org.list_accounts()["Accounts"]} == {ACCOUNT, member}
    assert org.list_parents(ChildId=member)["Parents"] == [{"Id": root["Id"], "Type": "ROOT"}]

    deny_sqs = org.create_policy(Name="no-sqs", Description="d", Type="SERVICE_CONTROL_POLICY", Content=json.dumps(
        {"Version": "2012-10-17", "Statement": [{"Effect": "Deny", "Action": "sqs:*", "Resource": "*"}]}))["Policy"]
    pid = deny_sqs["PolicySummary"]["Id"]
    org.update_policy(PolicyId=pid, Description="no queues")
    assert org.describe_policy(PolicyId=pid)["Policy"]["PolicySummary"]["Description"] == "no queues"
    assert {p["Name"] for p in org.list_policies(Filter="SERVICE_CONTROL_POLICY")["Policies"]} == {"FullAWSAccess", "no-sqs"}
    org.attach_policy(PolicyId=pid, TargetId=member)
    assert {p["Id"] for p in org.list_policies_for_target(TargetId=member, Filter="SERVICE_CONTROL_POLICY")["Policies"]} == {"p-FullAWSAccess", pid}
    assert org.list_targets_for_policy(PolicyId=pid)["Targets"][0]["TargetId"] == member

    creds = assume(url, f"arn:aws:iam::{member}:role/OrganizationAccountAccessRole")
    assert client(url, "sts", **creds).get_caller_identity()["Account"] == member
    client(url, "sns", **creds).list_topics()
    assert denied(lambda: client(url, "sqs", **creds).list_queues()).endswith(
        "with an explicit deny in a service control policy")
    client(url, "sqs").list_queues()  # the management account is never restricted by SCPs

    ou = org.create_organizational_unit(ParentId=root["Id"], Name="sandbox")["OrganizationalUnit"]
    org.update_organizational_unit(OrganizationalUnitId=ou["Id"], Name="sandboxes")
    assert org.describe_organizational_unit(OrganizationalUnitId=ou["Id"])["OrganizationalUnit"]["Name"] == "sandboxes"
    assert [u["Id"] for u in org.list_organizational_units_for_parent(ParentId=root["Id"])["OrganizationalUnits"]] == [ou["Id"]]
    org.move_account(AccountId=member, SourceParentId=root["Id"], DestinationParentId=ou["Id"])
    assert [a["Id"] for a in org.list_accounts_for_parent(ParentId=ou["Id"])["Accounts"]] == [member]
    assert org.list_children(ParentId=ou["Id"], ChildType="ACCOUNT")["Children"] == [{"Id": member, "Type": "ACCOUNT"}]
    org.detach_policy(PolicyId="p-FullAWSAccess", TargetId=ou["Id"])
    assert denied(lambda: client(url, "sns", **creds).list_topics()).endswith(
        "because no service control policy allows the sns:ListTopics action")
    with pytest.raises(ClientError) as e:
        org.delete_organizational_unit(OrganizationalUnitId=ou["Id"])
    assert e.value.response["Error"]["Code"] == "OrganizationalUnitNotEmptyException"
    org.move_account(AccountId=member, SourceParentId=ou["Id"], DestinationParentId=root["Id"])
    org.delete_organizational_unit(OrganizationalUnitId=ou["Id"])

    with pytest.raises(ClientError) as e:
        org.delete_policy(PolicyId=pid)
    assert e.value.response["Error"]["Code"] == "PolicyInUseException"
    org.detach_policy(PolicyId=pid, TargetId=member)
    org.delete_policy(PolicyId=pid)
    client(url, "sqs", **creds).list_queues()
    org.disable_policy_type(RootId=root["Id"], PolicyType="SERVICE_CONTROL_POLICY")

    org.enable_aws_service_access(ServicePrincipal="config.amazonaws.com")
    assert [s["ServicePrincipal"] for s in org.list_aws_service_access_for_organization()["EnabledServicePrincipals"]] == ["config.amazonaws.com"]
    org.disable_aws_service_access(ServicePrincipal="config.amazonaws.com")
    org.tag_resource(ResourceId=member, Tags=[{"Key": "k", "Value": "v"}])
    org.untag_resource(ResourceId=member, TagKeys=["k"])
    assert org.list_tags_for_resource(ResourceId=member)["Tags"] == []

    second = org.create_account(Email="b@example.com", AccountName="b")["CreateAccountStatus"]["AccountId"]
    org.close_account(AccountId=second)
    with pytest.raises(ClientError) as e:
        org.delete_organization()
    assert e.value.response["Error"]["Code"] == "OrganizationNotEmptyException"
    org.remove_account_from_organization(AccountId=member)
    org.delete_organization()
