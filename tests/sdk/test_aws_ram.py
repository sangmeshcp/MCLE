# verifies(L2): aws/ram: CreateResourceShare, UpdateResourceShare, DeleteResourceShare, GetResourceShares
# verifies(L2): aws/ram: AssociateResourceShare, DisassociateResourceShare, GetResourceShareAssociations
# verifies(L2): aws/ram: GetResourceShareInvitations, AcceptResourceShareInvitation, RejectResourceShareInvitation
# verifies(L2): aws/ram: ListResources, EnableSharingWithAwsOrganization, TagResource, UntagResource
# verifies(L2): aws/ram: CreatePermission, GetPermission, DeletePermission, ListPermissions, ListResourceSharePermissions
# verifies(L1): aws/ram: ListResourceTypes
import json

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

OTHER = "222222222222"
SUBNET = "arn:aws:ec2:us-east-1:000000000000:subnet/subnet-1"


def client(sandbox, account=None):
    url, sb = sandbox
    ram = boto3.client("ram", endpoint_url=url, region_name="us-east-1",
                       aws_access_key_id=account or sb["access_key"], aws_secret_access_key="x",
                       config=Config(retries={"max_attempts": 1}))
    # A twelve-digit key names the account; the header keeps it in this test's sandbox.
    ram.meta.events.register("before-send", lambda request, **_: request.headers.__setitem__("x-mcle-sandbox", sb["id"]))
    return ram


def error_of(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_shares_and_invitations(sandbox):
    ram = client(sandbox)
    assert error_of(ram.create_resource_share, name="closed", principals=[OTHER],
                    allowExternalPrincipals=False) == "OperationNotPermittedException"
    share = ram.create_resource_share(name="net", resourceArns=[SUBNET], principals=[OTHER],
                                      tags=[{"key": "a", "value": "1"}])["resourceShare"]
    arn = share["resourceShareArn"]
    link = ram.get_resource_share_associations(associationType="PRINCIPAL")["resourceShareAssociations"][0]
    assert link["status"] == "ASSOCIATING" and link["external"]
    assert ram.list_resources(resourceOwner="SELF")["resources"][0]["type"] == "ec2:Subnet"

    other = client(sandbox, OTHER)
    assert other.get_resource_shares(resourceOwner="OTHER-ACCOUNTS")["resourceShares"] == []
    invitation = other.get_resource_share_invitations()["resourceShareInvitations"][0]
    assert invitation["resourceShareArn"] == arn and invitation["status"] == "PENDING"
    iarn = invitation["resourceShareInvitationArn"]
    other.accept_resource_share_invitation(resourceShareInvitationArn=iarn)
    assert error_of(other.reject_resource_share_invitation,
                    resourceShareInvitationArn=iarn) == "ResourceShareInvitationAlreadyAcceptedException"
    assert other.get_resource_shares(resourceOwner="OTHER-ACCOUNTS")["resourceShares"][0]["name"] == "net"
    assert other.list_resources(resourceOwner="OTHER-ACCOUNTS")["resources"][0]["arn"] == SUBNET

    ram.update_resource_share(resourceShareArn=arn, name="renamed")
    ram.tag_resource(resourceShareArn=arn, tags=[{"key": "b", "value": "2"}])
    ram.untag_resource(resourceShareArn=arn, tagKeys=["a"])
    got = ram.get_resource_shares(resourceOwner="SELF", tagFilters=[{"tagKey": "b"}])["resourceShares"][0]
    assert got["name"] == "renamed" and got["tags"] == [{"key": "b", "value": "2"}]

    ram.disassociate_resource_share(resourceShareArn=arn, principals=[OTHER])
    assert other.get_resource_shares(resourceOwner="OTHER-ACCOUNTS")["resourceShares"] == []
    ram.associate_resource_share(resourceShareArn=arn, principals=[OTHER])
    pending = other.get_resource_share_invitations()["resourceShareInvitations"]
    newest = [i for i in pending if i["status"] == "PENDING"][0]
    other.reject_resource_share_invitation(resourceShareInvitationArn=newest["resourceShareInvitationArn"])
    ram.delete_resource_share(resourceShareArn=arn)
    assert ram.get_resource_shares(resourceOwner="SELF")["resourceShares"][0]["status"] == "DELETED"
    assert error_of(ram.associate_resource_share, resourceShareArn=arn,
                    principals=[OTHER]) == "InvalidStateTransitionException"


def test_permissions_and_organization(sandbox):
    ram = client(sandbox)
    org = "arn:aws:organizations::000000000000:organization/o-abc"
    assert error_of(ram.create_resource_share, name="org", principals=[org]) == "OperationNotPermittedException"
    assert ram.enable_sharing_with_aws_organization()["returnValue"]
    policy = json.dumps({"Effect": "Allow", "Action": ["ec2:RunInstances"]})
    permission = ram.create_permission(name="run", resourceType="ec2:Subnet", policyTemplate=policy)["permission"]
    parn = permission["arn"]
    assert ram.get_permission(permissionArn=parn)["permission"]["permission"] == policy
    assert ram.list_permissions()["permissions"][0]["name"] == "run"
    arn = ram.create_resource_share(name="org", principals=[org],
                                    permissionArns=[parn])["resourceShare"]["resourceShareArn"]
    assert ram.list_resource_share_permissions(resourceShareArn=arn)["permissions"][0]["arn"] == parn
    assert error_of(ram.delete_permission, permissionArn=parn) == "OperationNotPermittedException"
    ram.delete_resource_share(resourceShareArn=arn)
    assert ram.delete_permission(permissionArn=parn)["returnValue"]
    assert ram.list_resource_types()["resourceTypes"]
