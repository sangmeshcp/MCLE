# verifies(L2): aws/iam: CreateGroup, GetGroup, UpdateGroup, DeleteGroup, ListGroups, AddUserToGroup, RemoveUserFromGroup, ListGroupsForUser
# verifies(L2): aws/iam: AttachGroupPolicy, DetachGroupPolicy, ListAttachedGroupPolicies, PutGroupPolicy, GetGroupPolicy, DeleteGroupPolicy, ListGroupPolicies
# verifies(L2): aws/iam: TagRole, UntagRole, ListRoleTags, TagUser, UntagUser, ListUserTags, TagPolicy, UntagPolicy, ListPolicyTags
# verifies(L2): aws/iam: TagInstanceProfile, UntagInstanceProfile, ListInstanceProfileTags, TagOpenIDConnectProvider, UntagOpenIDConnectProvider
# verifies(L2): aws/iam: UpdateOpenIDConnectProviderThumbprint, AddClientIDToOpenIDConnectProvider, RemoveClientIDFromOpenIDConnectProvider
# verifies(L2): aws/iam: CreatePolicyVersion, SetDefaultPolicyVersion, DeletePolicyVersion, ListPolicyVersions, GetPolicyVersion
# verifies(L2): aws/iam: UpdateUser, UpdateRoleDescription, UpdateAccessKey, CreateLoginProfile, GetLoginProfile, UpdateLoginProfile, DeleteLoginProfile
# verifies(L1): aws/iam: GetAccessKeyLastUsed, ListVirtualMFADevices
# verifies(L2): aws/iam: CreateServiceLinkedRole, DeleteServiceLinkedRole, GetServiceLinkedRoleDeletionStatus
# verifies(L2): aws/iam: CreateAccountAlias, DeleteAccountAlias, ListAccountAliases, GetAccountSummary, SetSecurityTokenServicePreferences
# verifies(L2): aws/iam: UpdateAccountPasswordPolicy, GetAccountPasswordPolicy, DeleteAccountPasswordPolicy
# verifies(L2): aws/iam: SimulateCustomPolicy, SimulatePrincipalPolicy, ListPolicies
import json

import boto3
import pytest
from botocore.exceptions import ClientError

from conftest import start

TRUST = json.dumps({"Version": "2012-10-17", "Statement": [
    {"Effect": "Allow", "Principal": {"Service": "lambda.amazonaws.com"}, "Action": "sts:AssumeRole"}]})


def doc(*actions, effect="Allow", resource="*"):
    return json.dumps({"Version": "2012-10-17", "Statement": [
        {"Effect": effect, "Action": list(actions), "Resource": resource}]})


def client(url, name, key="test", secret="test"):
    return boto3.client(name, endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=key, aws_secret_access_key=secret)


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


@pytest.fixture
def iam(sandbox):
    url, sb = sandbox
    return client(url, "iam", sb["access_key"], "x")


def test_groups(iam):
    group = iam.create_group(GroupName="devs", Path="/eng/")["Group"]
    assert group["Arn"] == "arn:aws:iam::000000000000:group/eng/devs" and group["GroupId"].startswith("AGPA")
    assert code(iam.create_group, GroupName="devs") == "EntityAlreadyExists"
    for name in ("ann", "bob"):
        iam.create_user(UserName=name)
        iam.add_user_to_group(GroupName="devs", UserName=name)
    iam.add_user_to_group(GroupName="devs", UserName="ann")
    got = iam.get_group(GroupName="devs")
    assert [u["UserName"] for u in got["Users"]] == ["ann", "bob"] and got["Group"]["CreateDate"]
    assert [u["UserName"] for p in iam.get_paginator("get_group").paginate(
        GroupName="devs", PaginationConfig={"PageSize": 1}) for u in p["Users"]] == ["ann", "bob"]

    policy = iam.create_policy(PolicyName="p", PolicyDocument=doc("s3:GetObject"))["Policy"]["Arn"]
    iam.attach_group_policy(GroupName="devs", PolicyArn=policy)
    assert iam.list_attached_group_policies(GroupName="devs")["AttachedPolicies"] == [
        {"PolicyName": "p", "PolicyArn": policy}]
    assert [g["GroupName"] for g in iam.list_entities_for_policy(PolicyArn=policy)["PolicyGroups"]] == ["devs"]
    iam.put_group_policy(GroupName="devs", PolicyName="in", PolicyDocument=doc("sqs:*"))
    assert iam.list_group_policies(GroupName="devs")["PolicyNames"] == ["in"]
    inline = iam.get_group_policy(GroupName="devs", PolicyName="in")
    assert inline["GroupName"] == "devs" and inline["PolicyDocument"]["Statement"][0]["Action"] == ["sqs:*"]

    iam.update_group(GroupName="devs", NewGroupName="builders", NewPath="/")
    assert code(iam.get_group, GroupName="devs") == "NoSuchEntity"
    assert [g["Arn"] for g in iam.list_groups_for_user(UserName="ann")["Groups"]] == [
        "arn:aws:iam::000000000000:group/builders"]
    assert iam.list_groups(PathPrefix="/eng/")["Groups"] == []
    assert [g["GroupName"] for g in iam.list_groups()["Groups"]] == ["builders"]

    assert code(iam.delete_group, GroupName="builders") == "DeleteConflict"
    for name in ("ann", "bob"):
        iam.remove_user_from_group(GroupName="builders", UserName=name)
    assert code(iam.remove_user_from_group, GroupName="builders", UserName="ann") == "NoSuchEntity"
    assert code(iam.delete_group, GroupName="builders") == "DeleteConflict"
    iam.detach_group_policy(GroupName="builders", PolicyArn=policy)
    iam.delete_group_policy(GroupName="builders", PolicyName="in")
    iam.delete_group(GroupName="builders")
    assert iam.list_groups()["Groups"] == []


def test_tags(iam):
    iam.create_role(RoleName="r", AssumeRolePolicyDocument=TRUST, Tags=[{"Key": "a", "Value": "1"}])
    iam.create_user(UserName="u")
    iam.create_instance_profile(InstanceProfileName="i")
    arn = iam.create_policy(PolicyName="p", PolicyDocument=doc("s3:*"))["Policy"]["Arn"]
    for kind, ref in (("role", {"RoleName": "r"}), ("user", {"UserName": "u"}), ("policy", {"PolicyArn": arn}),
                      ("instance_profile", {"InstanceProfileName": "i"})):
        getattr(iam, f"tag_{kind}")(Tags=[{"Key": "a", "Value": "2"}, {"Key": "b", "Value": "3"}], **ref)
        getattr(iam, f"untag_{kind}")(TagKeys=["b"], **ref)
        assert getattr(iam, f"list_{kind}_tags")(**ref)["Tags"] == [{"Key": "a", "Value": "2"}]
    assert iam.get_role(RoleName="r")["Role"]["Tags"] == [{"Key": "a", "Value": "2"}]
    iam.update_role_description(RoleName="r", Description="new")
    assert iam.get_role(RoleName="r")["Role"]["Description"] == "new"


def test_oidc_provider_changes(iam):
    arn = iam.create_open_id_connect_provider(
        Url="https://idp.example.com/x", ClientIDList=["one"], ThumbprintList=["a" * 40])["OpenIDConnectProviderArn"]
    ref = {"OpenIDConnectProviderArn": arn}
    iam.add_client_id_to_open_id_connect_provider(ClientID="two", **ref)
    iam.remove_client_id_from_open_id_connect_provider(ClientID="one", **ref)
    iam.update_open_id_connect_provider_thumbprint(ThumbprintList=["b" * 40], **ref)
    iam.tag_open_id_connect_provider(Tags=[{"Key": "a", "Value": "1"}, {"Key": "b", "Value": "2"}], **ref)
    iam.untag_open_id_connect_provider(TagKeys=["a"], **ref)
    got = iam.get_open_id_connect_provider(**ref)
    assert got["Url"] == "idp.example.com/x" and got["ClientIDList"] == ["two"]
    assert got["ThumbprintList"] == ["b" * 40] and got["Tags"] == [{"Key": "b", "Value": "2"}]


def test_policy_versions(iam):
    arn = iam.create_policy(PolicyName="p", PolicyDocument=doc("s3:GetObject"))["Policy"]["Arn"]
    for n in range(2, 6):
        made = iam.create_policy_version(PolicyArn=arn, PolicyDocument=doc(f"sqs:V{n}"), SetAsDefault=n == 3)
        assert made["PolicyVersion"]["VersionId"] == f"v{n}"
    assert code(iam.create_policy_version, PolicyArn=arn, PolicyDocument=doc("s3:*")) == "LimitExceeded"
    assert [(v["VersionId"], v["IsDefaultVersion"]) for v in iam.list_policy_versions(PolicyArn=arn)["Versions"]] == [
        ("v5", False), ("v4", False), ("v3", True), ("v2", False), ("v1", False)]
    assert iam.get_policy(PolicyArn=arn)["Policy"]["DefaultVersionId"] == "v3"
    assert code(iam.delete_policy_version, PolicyArn=arn, VersionId="v3") == "DeleteConflict"
    iam.delete_policy_version(PolicyArn=arn, VersionId="v5")
    assert iam.create_policy_version(PolicyArn=arn, PolicyDocument=doc("s3:*"))["PolicyVersion"]["VersionId"] == "v6"
    iam.set_default_policy_version(PolicyArn=arn, VersionId="v1")
    v1 = iam.get_policy_version(PolicyArn=arn, VersionId="v1")["PolicyVersion"]
    assert v1["IsDefaultVersion"] and v1["Document"]["Statement"][0]["Action"] == ["s3:GetObject"]
    assert code(iam.get_policy_version, PolicyArn=arn, VersionId="v5") == "NoSuchEntity"


def test_aws_managed_policies(iam):
    arn = "arn:aws:iam::aws:policy/AmazonDynamoDBReadOnlyAccess"
    iam.create_role(RoleName="r", AssumeRolePolicyDocument=TRUST)
    iam.attach_role_policy(RoleName="r", PolicyArn=arn)
    got = iam.get_policy(PolicyArn=arn)["Policy"]
    assert got["PolicyName"] == "AmazonDynamoDBReadOnlyAccess" and got["AttachmentCount"] == 1
    iam.create_policy(PolicyName="mine", PolicyDocument=doc("s3:*"))
    pages = iam.get_paginator("list_policies").paginate(PaginationConfig={"PageSize": 20})
    names = [p["PolicyName"] for page in pages for p in page["Policies"]]
    assert {"mine", "AmazonDynamoDBReadOnlyAccess", "AdministratorAccess"} <= set(names)
    assert len(names) == len(set(names))
    assert [p["PolicyName"] for p in iam.list_policies(Scope="Local")["Policies"]] == ["mine"]
    assert [p["Arn"] for p in iam.list_policies(Scope="AWS", OnlyAttached=True)["Policies"]] == [arn]
    assert code(iam.create_policy_version, PolicyArn=arn, PolicyDocument=doc("s3:*")) == "AccessDenied"
    assert code(iam.get_policy, PolicyArn="arn:aws:iam::aws:policy/NoSuchThing") == "NoSuchEntity"


def test_renaming_a_user_keeps_its_keys(iam):
    iam.create_user(UserName="old")
    key = iam.create_access_key(UserName="old")["AccessKey"]["AccessKeyId"]
    iam.create_user(UserName="taken")
    assert code(iam.update_user, UserName="old", NewUserName="taken") == "EntityAlreadyExists"
    iam.update_user(UserName="old", NewUserName="new", NewPath="/team/")
    assert iam.get_user(UserName="new")["User"]["Arn"] == "arn:aws:iam::000000000000:user/team/new"
    assert code(iam.get_user, UserName="old") == "NoSuchEntity"
    assert [k["AccessKeyId"] for k in iam.list_access_keys(UserName="new")["AccessKeyMetadata"]] == [key]
    used = iam.get_access_key_last_used(AccessKeyId=key)
    assert used["UserName"] == "new" and used["AccessKeyLastUsed"]["ServiceName"] == "N/A"


def test_login_profiles(iam):
    iam.create_user(UserName="u")
    assert code(iam.get_login_profile, UserName="u") == "NoSuchEntity"
    made = iam.create_login_profile(UserName="u", Password="a-Long-passw0rd", PasswordResetRequired=True)
    assert made["LoginProfile"]["PasswordResetRequired"] is True
    assert code(iam.create_login_profile, UserName="u", Password="x") == "EntityAlreadyExists"
    iam.update_login_profile(UserName="u", PasswordResetRequired=False)
    assert iam.get_login_profile(UserName="u")["LoginProfile"]["PasswordResetRequired"] is False
    iam.delete_login_profile(UserName="u")
    assert code(iam.delete_login_profile, UserName="u") == "NoSuchEntity"


def test_service_linked_roles(iam):
    role = iam.create_service_linked_role(AWSServiceName="autoscaling.amazonaws.com", CustomSuffix="x")["Role"]
    assert role["Arn"] == ("arn:aws:iam::000000000000:role/aws-service-role/autoscaling.amazonaws.com/"
                           "AWSServiceRoleForAutoScaling_x")
    assert code(iam.create_service_linked_role, AWSServiceName="autoscaling.amazonaws.com",
                CustomSuffix="x") == "InvalidInput"
    task = iam.delete_service_linked_role(RoleName=role["RoleName"])["DeletionTaskId"]
    assert iam.get_service_linked_role_deletion_status(DeletionTaskId=task)["Status"] == "SUCCEEDED"
    assert code(iam.get_role, RoleName=role["RoleName"]) == "NoSuchEntity"
    iam.create_role(RoleName="mine", AssumeRolePolicyDocument=TRUST)
    assert code(iam.delete_service_linked_role, RoleName="mine") == "InvalidInput"


def test_account_settings(iam):
    iam.create_account_alias(AccountAlias="acme")
    assert iam.list_account_aliases()["AccountAliases"] == ["acme"]
    assert code(iam.delete_account_alias, AccountAlias="other") == "NoSuchEntity"
    iam.delete_account_alias(AccountAlias="acme")
    assert iam.list_account_aliases()["AccountAliases"] == []

    assert code(iam.get_account_password_policy) == "NoSuchEntity"
    iam.update_account_password_policy(MinimumPasswordLength=14, RequireSymbols=True, MaxPasswordAge=90)
    policy = iam.get_account_password_policy()["PasswordPolicy"]
    assert policy["MinimumPasswordLength"] == 14 and policy["RequireSymbols"] and policy["ExpirePasswords"]
    assert policy["RequireNumbers"] is False
    iam.delete_account_password_policy()
    assert code(iam.delete_account_password_policy) == "NoSuchEntity"

    iam.create_user(UserName="u")
    iam.set_security_token_service_preferences(GlobalEndpointTokenVersion="v2Token")
    assert iam.list_virtual_mfa_devices()["VirtualMFADevices"] == []
    summary = iam.get_account_summary()["SummaryMap"]
    assert summary["Users"] == 1 and summary["GlobalEndpointTokenVersion"] == 2


def test_simulation(iam):
    def decisions(result):
        return [(r["EvalActionName"], r["EvalDecision"]) for r in result["EvaluationResults"]]

    got = iam.simulate_custom_policy(
        PolicyInputList=[doc("s3:Get*", resource="arn:aws:s3:::b/*"), doc("s3:GetSecret", effect="Deny")],
        ActionNames=["s3:GetObject", "s3:GetSecret", "s3:PutObject"], ResourceArns=["arn:aws:s3:::b/k"])
    assert decisions(got) == [
        ("s3:GetObject", "allowed"), ("s3:GetSecret", "explicitDeny"), ("s3:PutObject", "implicitDeny")]

    iam.create_group(GroupName="g")
    iam.put_group_policy(GroupName="g", PolicyName="p", PolicyDocument=doc("sqs:*", "sns:*"))
    user = iam.create_user(UserName="u")["User"]["Arn"]
    iam.add_user_to_group(GroupName="g", UserName="u")
    cap = iam.create_policy(PolicyName="cap", PolicyDocument=doc("sqs:*"))["Policy"]["Arn"]
    iam.put_user_permissions_boundary(UserName="u", PermissionsBoundary=cap)
    got = iam.simulate_principal_policy(PolicySourceArn=user, ActionNames=["sqs:SendMessage", "sns:Publish"])
    assert decisions(got) == [("sqs:SendMessage", "allowed"), ("sns:Publish", "implicitDeny")]
    assert got["EvaluationResults"][0]["MatchedStatements"][0]["SourcePolicyId"] == "group_g_p"
    assert code(iam.simulate_principal_policy, PolicySourceArn=user + "x", ActionNames=["a:b"]) == "NoSuchEntity"


@pytest.fixture
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_group_policies_versions_and_inactive_keys_decide_requests(enforcing):
    iam = client(enforcing, "iam")
    iam.create_user(UserName="u")
    iam.create_group(GroupName="g")
    policy = iam.create_policy(PolicyName="p", PolicyDocument=doc("sqs:*"))["Policy"]["Arn"]
    iam.attach_group_policy(GroupName="g", PolicyArn=policy)
    key = iam.create_access_key(UserName="u")["AccessKey"]
    sqs = client(enforcing, "sqs", key["AccessKeyId"], key["SecretAccessKey"])
    assert "AccessDenied" in code(sqs.list_queues)
    iam.add_user_to_group(GroupName="g", UserName="u")
    sqs.list_queues()
    iam.create_policy_version(PolicyArn=policy, PolicyDocument=doc("sns:*"), SetAsDefault=True)
    assert "AccessDenied" in code(sqs.list_queues)
    iam.set_default_policy_version(PolicyArn=policy, VersionId="v1")
    sqs.list_queues()
    iam.update_access_key(UserName="u", AccessKeyId=key["AccessKeyId"], Status="Inactive")
    assert "AccessDenied" in code(sqs.list_queues)
