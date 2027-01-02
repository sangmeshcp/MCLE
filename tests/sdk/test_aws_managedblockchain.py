# verifies(L2): aws/managedblockchain: CreateNetwork, GetNetwork, ListNetworks, GetMember, ListMembers, DeleteMember
# verifies(L2): aws/managedblockchain: CreateNode, GetNode, ListNodes, DeleteNode
# verifies(L2): aws/managedblockchain: CreateAccessor, GetAccessor, ListAccessors, DeleteAccessor
# verifies(L2): aws/managedblockchain: TagResource, UntagResource, ListTagsForResource
"""Managed Blockchain records over boto3."""
import pytest
from botocore.exceptions import ClientError

from test_aws_iam_resources import client


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_fabric_network(mcle):
    chain = client(mcle, "managedblockchain")
    request = dict(
        Name="ledger", Framework="HYPERLEDGER_FABRIC", FrameworkVersion="2.2",
        FrameworkConfiguration={"Fabric": {"Edition": "STARTER"}},
        VotingPolicy={"ApprovalThresholdPolicy": {"ThresholdPercentage": 50}},
        MemberConfiguration={"Name": "first", "FrameworkConfiguration": {
            "Fabric": {"AdminUsername": "admin", "AdminPassword": "Passw0rdPassw0rd"}}})
    made = chain.create_network(ClientRequestToken="1", **request)
    network, member = made["NetworkId"], made["MemberId"]
    assert chain.create_network(ClientRequestToken="1", **request)["NetworkId"] == network
    assert code(chain.create_network, ClientRequestToken="2", **request) == "ResourceAlreadyExistsException"
    assert chain.get_network(NetworkId=network)["Network"]["Status"] == "AVAILABLE"
    assert [n["Id"] for n in chain.list_networks(Name="ledger")["Networks"]] == [network]
    got = chain.get_member(NetworkId=network, MemberId=member)["Member"]
    assert got["FrameworkAttributes"]["Fabric"] == {"AdminUsername": "admin"}
    assert chain.list_members(NetworkId=network)["Members"][0]["IsOwned"]

    node = chain.create_node(NetworkId=network, MemberId=member, ClientRequestToken="n",
                             NodeConfiguration={"InstanceType": "bc.t3.small"})["NodeId"]
    assert chain.get_node(NetworkId=network, MemberId=member, NodeId=node)["Node"]["InstanceType"] == "bc.t3.small"
    assert len(chain.list_nodes(NetworkId=network, MemberId=member)["Nodes"]) == 1

    arn = chain.get_network(NetworkId=network)["Network"]["Arn"]
    chain.tag_resource(ResourceArn=arn, Tags={"a": "1", "b": "2"})
    chain.untag_resource(ResourceArn=arn, TagKeys=["a"])
    assert chain.list_tags_for_resource(ResourceArn=arn)["Tags"] == {"b": "2"}

    accessor = chain.create_accessor(ClientRequestToken="a", AccessorType="BILLING_TOKEN")
    assert chain.get_accessor(AccessorId=accessor["AccessorId"])["Accessor"]["BillingToken"] == accessor["BillingToken"]
    assert len(chain.list_accessors()["Accessors"]) == 1
    chain.delete_accessor(AccessorId=accessor["AccessorId"])

    chain.delete_node(NetworkId=network, MemberId=member, NodeId=node)
    chain.delete_member(NetworkId=network, MemberId=member)
    assert code(chain.get_network, NetworkId=network) == "ResourceNotFoundException"
