# verifies(L2): aws/codeconnections: CreateConnection, GetConnection, ListConnections, DeleteConnection
# verifies(L2): aws/codeconnections: CreateHost, GetHost, ListHosts, UpdateHost, DeleteHost
# verifies(L2): aws/codeconnections: TagResource, UntagResource, ListTagsForResource
import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError


def client(sandbox):
    url, sb = sandbox
    return boto3.client("codeconnections", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x",
                        config=Config(retries={"max_attempts": 1}))


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_connections_and_hosts(sandbox):
    cc = client(sandbox)
    made = cc.create_connection(ConnectionName="gh", ProviderType="GitHub",
                                Tags=[{"Key": "a", "Value": "1"}])
    arn = made["ConnectionArn"]
    got = cc.get_connection(ConnectionArn=arn)["Connection"]
    assert got["ConnectionStatus"] == "PENDING" and got["OwnerAccountId"] == "000000000000"
    host = cc.create_host(Name="ghe", ProviderType="GitHubEnterpriseServer",
                          ProviderEndpoint="https://git.example.com")["HostArn"]
    assert code(cc.create_host, Name="ghe", ProviderType="GitHub", ProviderEndpoint="https://x") \
        == "ResourceUnavailableException"
    cc.update_host(HostArn=host, ProviderEndpoint="https://git2.example.com")
    assert cc.get_host(HostArn=host)["ProviderEndpoint"] == "https://git2.example.com"
    assert cc.list_hosts()["Hosts"][0]["HostArn"] == host
    on_host = cc.create_connection(ConnectionName="on-host", HostArn=host)["ConnectionArn"]
    assert cc.get_connection(ConnectionArn=on_host)["Connection"]["ProviderType"] == "GitHubEnterpriseServer"
    assert code(cc.delete_host, HostArn=host) == "ResourceUnavailableException"
    assert len(cc.list_connections()["Connections"]) == 2
    assert [c["ConnectionArn"] for c in cc.list_connections(ProviderTypeFilter="GitHub")["Connections"]] == [arn]
    first = cc.list_connections(MaxResults=1)
    assert len(cc.list_connections(MaxResults=1, NextToken=first["NextToken"])["Connections"]) == 1
    cc.tag_resource(ResourceArn=arn, Tags=[{"Key": "b", "Value": "2"}])
    cc.untag_resource(ResourceArn=arn, TagKeys=["a"])
    assert cc.list_tags_for_resource(ResourceArn=arn)["Tags"] == [{"Key": "b", "Value": "2"}]
    cc.delete_connection(ConnectionArn=on_host)
    cc.delete_host(HostArn=host)
    cc.delete_connection(ConnectionArn=arn)
    assert code(cc.get_connection, ConnectionArn=arn) == "ResourceNotFoundException"
