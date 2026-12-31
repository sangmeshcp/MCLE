# verifies(L2): aws/ssoadmin: ListInstances, DescribeInstance, UpdateInstance, CreatePermissionSet, DescribePermissionSet, UpdatePermissionSet, DeletePermissionSet, ListPermissionSets
# verifies(L2): aws/ssoadmin: AttachManagedPolicyToPermissionSet, DetachManagedPolicyFromPermissionSet, ListManagedPoliciesInPermissionSet
# verifies(L2): aws/ssoadmin: AttachCustomerManagedPolicyReferenceToPermissionSet, DetachCustomerManagedPolicyReferenceFromPermissionSet, ListCustomerManagedPolicyReferencesInPermissionSet
# verifies(L2): aws/ssoadmin: PutInlinePolicyToPermissionSet, GetInlinePolicyForPermissionSet, DeleteInlinePolicyFromPermissionSet
# verifies(L2): aws/ssoadmin: PutPermissionsBoundaryToPermissionSet, GetPermissionsBoundaryForPermissionSet, DeletePermissionsBoundaryFromPermissionSet
# verifies(L2): aws/ssoadmin: CreateAccountAssignment, DeleteAccountAssignment, DescribeAccountAssignmentCreationStatus, DescribeAccountAssignmentDeletionStatus
# verifies(L2): aws/ssoadmin: ListAccountAssignmentCreationStatus, ListAccountAssignmentDeletionStatus, ListAccountAssignments, ListAccountAssignmentsForPrincipal
# verifies(L2): aws/ssoadmin: ProvisionPermissionSet, DescribePermissionSetProvisioningStatus, ListPermissionSetProvisioningStatus, ListAccountsForProvisionedPermissionSet
# verifies(L2): aws/ssoadmin: ListPermissionSetsProvisionedToAccount, TagResource, UntagResource, ListTagsForResource
# verifies(L2): aws/identitystore: CreateUser, DescribeUser, UpdateUser, DeleteUser, ListUsers, GetUserId, CreateGroup, DescribeGroup, UpdateGroup, DeleteGroup, ListGroups, GetGroupId
# verifies(L2): aws/identitystore: CreateGroupMembership, DescribeGroupMembership, DeleteGroupMembership, GetGroupMembershipId, ListGroupMemberships, ListGroupMembershipsForMember, IsMemberInGroups
# verifies(L2): aws/identitystore: ListIdentityStores, DescribeIdentityStore
"""IAM Identity Center (sso-admin and identitystore) with boto3."""

import json
import threading

from aws_catalogue import client, code, denied, enforce
from conftest import start

ACCOUNT = "111122223333"
ADMIN = "arn:aws:iam::aws:policy/AdministratorAccess"


def operations(c):
    return set(c.meta.service_model.operation_names)


def setup(url):
    sso, ids = client(url, "sso-admin"), client(url, "identitystore")
    [instance] = sso.list_instances()["Instances"]
    return sso, ids, instance["InstanceArn"], instance["IdentityStoreId"]


def test_identity_store(mcle):
    _, ids, _, store = setup(mcle)
    user = ids.create_user(IdentityStoreId=store, UserName="ana", DisplayName="Ana",
                           Name={"GivenName": "Ana", "FamilyName": "Lee"},
                           Emails=[{"Value": "ana@example.com", "Primary": True}])["UserId"]
    assert code(ids.create_user, IdentityStoreId=store, UserName="ANA") == "ConflictException"
    assert code(ids.create_user, IdentityStoreId=store, UserName="bo",
                Emails=[{"Value": "Ana@example.com"}]) == "ConflictException"
    assert code(ids.create_user, IdentityStoreId="d-0000000000", UserName="x") == "ResourceNotFoundException"
    ids.update_user(IdentityStoreId=store, UserId=user, Operations=[
        {"AttributePath": "displayName", "AttributeValue": "Ana L"},
        {"AttributePath": "name.familyName", "AttributeValue": "Li"},
        {"AttributePath": "emails", "AttributeValue": [{"value": "a@example.com", "primary": True}]}])
    got = ids.describe_user(IdentityStoreId=store, UserId=user)
    assert (got["DisplayName"], got["Name"]["FamilyName"], got["Emails"][0]["Value"]) == ("Ana L", "Li", "a@example.com")
    by_email = {"UniqueAttribute": {"AttributePath": "emails.value", "AttributeValue": "a@example.com"}}
    assert ids.get_user_id(IdentityStoreId=store, AlternateIdentifier=by_email)["UserId"] == user
    assert ids.list_users(IdentityStoreId=store, Filters=[{"AttributePath": "UserName", "AttributeValue": "ana"}])["Users"]

    group = ids.create_group(IdentityStoreId=store, DisplayName="devs", Description="d")["GroupId"]
    ids.update_group(IdentityStoreId=store, GroupId=group,
                     Operations=[{"AttributePath": "description", "AttributeValue": "developers"}])
    assert ids.describe_group(IdentityStoreId=store, GroupId=group)["Description"] == "developers"
    by_name = {"UniqueAttribute": {"AttributePath": "displayName", "AttributeValue": "devs"}}
    assert ids.get_group_id(IdentityStoreId=store, AlternateIdentifier=by_name)["GroupId"] == group
    assert [g["GroupId"] for g in ids.list_groups(IdentityStoreId=store)["Groups"]] == [group]

    member = {"UserId": user}
    m = ids.create_group_membership(IdentityStoreId=store, GroupId=group, MemberId=member)["MembershipId"]
    assert code(ids.create_group_membership, IdentityStoreId=store, GroupId=group, MemberId=member) \
        == "ConflictException"
    assert ids.describe_group_membership(IdentityStoreId=store, MembershipId=m)["GroupId"] == group
    assert ids.get_group_membership_id(IdentityStoreId=store, GroupId=group, MemberId=member)["MembershipId"] == m
    assert ids.list_group_memberships(IdentityStoreId=store, GroupId=group)["GroupMemberships"]
    assert ids.list_group_memberships_for_member(IdentityStoreId=store, MemberId=member)["GroupMemberships"]
    [r] = ids.is_member_in_groups(IdentityStoreId=store, MemberId=member, GroupIds=[group])["Results"]
    assert r["MembershipExists"]
    # Newer than the oldest supported SDK.
    if "ListIdentityStores" in operations(ids):
        assert ids.list_identity_stores()["IdentityStores"][0]["IdentityStoreId"] == store
        assert ids.describe_identity_store(IdentityStoreId=store)["IdentityStoreArn"].endswith(store)

    ids.delete_group_membership(IdentityStoreId=store, MembershipId=m)
    ids.create_group_membership(IdentityStoreId=store, GroupId=group, MemberId=member)
    ids.delete_user(IdentityStoreId=store, UserId=user)
    assert not ids.list_group_memberships(IdentityStoreId=store, GroupId=group)["GroupMemberships"]
    ids.delete_group(IdentityStoreId=store, GroupId=group)
    assert code(ids.describe_group, IdentityStoreId=store, GroupId=group) == "ResourceNotFoundException"


def test_permission_sets_and_assignments(mcle):
    sso, ids, instance, store = setup(mcle)
    sso.update_instance(InstanceArn=instance, Name="local")
    assert sso.describe_instance(InstanceArn=instance)["Name"] == "local"
    made = sso.create_permission_set(InstanceArn=instance, Name="Admin", SessionDuration="PT2H",
                                     Tags=[{"Key": "a", "Value": "1"}])["PermissionSet"]
    arn = made["PermissionSetArn"]
    ps = {"InstanceArn": instance, "PermissionSetArn": arn}
    assert code(sso.create_permission_set, InstanceArn=instance, Name="Admin") == "ConflictException"
    assert code(sso.create_permission_set, InstanceArn=instance, Name="x", SessionDuration="PT13H") \
        == "ValidationException"
    sso.update_permission_set(**ps, Description="all", RelayState="https://example.com")
    assert sso.describe_permission_set(**ps)["PermissionSet"]["Description"] == "all"
    assert arn in sso.list_permission_sets(InstanceArn=instance)["PermissionSets"]

    sso.attach_managed_policy_to_permission_set(**ps, ManagedPolicyArn=ADMIN)
    assert code(sso.attach_managed_policy_to_permission_set, **ps, ManagedPolicyArn=ADMIN) == "ConflictException"
    assert sso.list_managed_policies_in_permission_set(**ps)["AttachedManagedPolicies"] \
        == [{"Arn": ADMIN, "Name": "AdministratorAccess"}]
    ref = {"Name": "team", "Path": "/"}
    sso.attach_customer_managed_policy_reference_to_permission_set(**ps, CustomerManagedPolicyReference=ref)
    assert sso.list_customer_managed_policy_references_in_permission_set(**ps)["CustomerManagedPolicyReferences"] == [ref]
    sso.detach_customer_managed_policy_reference_from_permission_set(**ps, CustomerManagedPolicyReference=ref)
    policy = json.dumps({"Version": "2012-10-17", "Statement": []})
    sso.put_inline_policy_to_permission_set(**ps, InlinePolicy=policy)
    assert sso.get_inline_policy_for_permission_set(**ps)["InlinePolicy"] == policy
    sso.delete_inline_policy_from_permission_set(**ps)
    assert sso.get_inline_policy_for_permission_set(**ps)["InlinePolicy"] == ""
    sso.put_permissions_boundary_to_permission_set(**ps, PermissionsBoundary={"ManagedPolicyArn": ADMIN})
    assert sso.get_permissions_boundary_for_permission_set(**ps)["PermissionsBoundary"]["ManagedPolicyArn"] == ADMIN
    sso.delete_permissions_boundary_from_permission_set(**ps)
    assert code(sso.get_permissions_boundary_for_permission_set, **ps) == "ResourceNotFoundException"
    sso.tag_resource(InstanceArn=instance, ResourceArn=arn, Tags=[{"Key": "b", "Value": "2"}])
    sso.untag_resource(InstanceArn=instance, ResourceArn=arn, TagKeys=["a"])
    assert sso.list_tags_for_resource(InstanceArn=instance, ResourceArn=arn)["Tags"] == [{"Key": "b", "Value": "2"}]

    user = ids.create_user(IdentityStoreId=store, UserName="assignee")["UserId"]
    target = {"TargetId": ACCOUNT, "TargetType": "AWS_ACCOUNT", "PrincipalType": "USER"}
    started = sso.create_account_assignment(**ps, **target, PrincipalId=user)["AccountAssignmentCreationStatus"]
    assert started["Status"] == "IN_PROGRESS"
    done = sso.describe_account_assignment_creation_status(
        InstanceArn=instance, AccountAssignmentCreationRequestId=started["RequestId"])
    assert done["AccountAssignmentCreationStatus"]["Status"] == "SUCCEEDED"
    ghost = sso.create_account_assignment(**ps, **target, PrincipalId="nobody")["AccountAssignmentCreationStatus"]
    failed = sso.describe_account_assignment_creation_status(
        InstanceArn=instance, AccountAssignmentCreationRequestId=ghost["RequestId"])["AccountAssignmentCreationStatus"]
    assert failed["Status"] == "FAILED" and "nobody" in failed["FailureReason"]
    assert sso.list_account_assignment_creation_status(
        InstanceArn=instance, Filter={"Status": "FAILED"})["AccountAssignmentsCreationStatus"]
    [a] = sso.list_account_assignments(**ps, AccountId=ACCOUNT)["AccountAssignments"]
    assert a["PrincipalId"] == user
    assert sso.list_account_assignments_for_principal(
        InstanceArn=instance, PrincipalId=user, PrincipalType="USER")["AccountAssignments"]
    assert sso.list_accounts_for_provisioned_permission_set(**ps)["AccountIds"] == [ACCOUNT]

    stale = {"ProvisioningStatus": "LATEST_PERMISSION_SET_NOT_PROVISIONED"}
    sso.update_permission_set(**ps, Description="changed")
    assert sso.list_permission_sets_provisioned_to_account(
        InstanceArn=instance, AccountId=ACCOUNT, **stale)["PermissionSets"] == [arn]
    p = sso.provision_permission_set(**ps, TargetType="ALL_PROVISIONED_ACCOUNTS")["PermissionSetProvisioningStatus"]
    assert sso.describe_permission_set_provisioning_status(
        InstanceArn=instance,
        ProvisionPermissionSetRequestId=p["RequestId"])["PermissionSetProvisioningStatus"]["Status"] == "SUCCEEDED"
    assert sso.list_permission_set_provisioning_status(InstanceArn=instance)["PermissionSetsProvisioningStatus"]
    assert not sso.list_accounts_for_provisioned_permission_set(**ps, **stale)["AccountIds"]

    assert code(sso.delete_permission_set, **ps) == "ConflictException"
    gone = sso.delete_account_assignment(**ps, **target, PrincipalId=user)["AccountAssignmentDeletionStatus"]
    assert sso.describe_account_assignment_deletion_status(
        InstanceArn=instance, AccountAssignmentDeletionRequestId=gone["RequestId"]
    )["AccountAssignmentDeletionStatus"]["Status"] == "SUCCEEDED"
    assert sso.list_account_assignment_deletion_status(InstanceArn=instance)["AccountAssignmentsDeletionStatus"]
    assert not sso.list_accounts_for_provisioned_permission_set(**ps)["AccountIds"]
    sso.detach_managed_policy_from_permission_set(**ps, ManagedPolicyArn=ADMIN)
    sso.delete_permission_set(**ps)
    assert code(sso.describe_permission_set, **ps) == "ResourceNotFoundException"


def test_concurrent_attachments_are_all_kept(mcle):
    sso, _, instance, _ = setup(mcle)
    arn = sso.create_permission_set(InstanceArn=instance, Name="Busy")["PermissionSet"]["PermissionSetArn"]
    ps = {"InstanceArn": instance, "PermissionSetArn": arn}
    threads = [threading.Thread(target=sso.attach_managed_policy_to_permission_set,
                                kwargs={**ps, "ManagedPolicyArn": f"arn:aws:iam::aws:policy/P{i}"})
               for i in range(12)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    assert len(sso.list_managed_policies_in_permission_set(**ps)["AttachedManagedPolicies"]) == 12


def test_identity_center_permissions_under_enforce():
    for url in start():
        admin, ids_admin, instance, store = setup(url)
        other = admin.create_permission_set(InstanceArn=instance, Name="other")["PermissionSet"]["PermissionSetArn"]
        mine = admin.create_permission_set(InstanceArn=instance, Name="mine")["PermissionSet"]["PermissionSetArn"]
        user = ids_admin.create_user(IdentityStoreId=store, UserName="u")["UserId"]
        sso, ids = enforce(url, ["sso-admin", "identitystore"],
                           {"Effect": "Allow", "Action": "sso:DescribePermissionSet", "Resource": [instance, mine]},
                           {"Effect": "Allow", "Action": "identitystore:DescribeUser",
                            "Resource": [f"arn:aws:identitystore::000000000000:identitystore/{store}",
                                         "arn:aws:identitystore:::user/*"]})
        sso.describe_permission_set(InstanceArn=instance, PermissionSetArn=mine)
        ids.describe_user(IdentityStoreId=store, UserId=user)
        denied(sso.describe_permission_set, InstanceArn=instance, PermissionSetArn=other)
        denied(sso.delete_permission_set, InstanceArn=instance, PermissionSetArn=mine)
        denied(ids.delete_user, IdentityStoreId=store, UserId=user)
