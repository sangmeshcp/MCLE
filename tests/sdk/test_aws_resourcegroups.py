# verifies(L2): aws/resourcegroups: CreateGroup, GetGroup, UpdateGroup, DeleteGroup, ListGroups
# verifies(L2): aws/resourcegroups: GetGroupQuery, UpdateGroupQuery, SearchResources, ListGroupResources
# verifies(L2): aws/resourcegroups: PutGroupConfiguration, GetGroupConfiguration, GetTags, Tag, Untag
import json

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError


def client(sandbox, name):
    url, sb = sandbox
    return boto3.client(name, endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"],
                        aws_secret_access_key="x", config=Config(retries={"max_attempts": 1}))


def error_of(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def tag_query(*types, env="prod"):
    return {"Type": "TAG_FILTERS_1_0", "Query": json.dumps(
        {"ResourceTypeFilters": list(types), "TagFilters": [{"Key": "env", "Values": [env]}]})}


def test_groups_and_members(sandbox):
    rg = client(sandbox, "resource-groups")
    sqs, sns = client(sandbox, "sqs"), client(sandbox, "sns")
    sqs.create_queue(QueueName="orders", tags={"env": "prod"})
    sqs.create_queue(QueueName="scratch", tags={"env": "dev"})
    topic = sns.create_topic(Name="alerts", Tags=[{"Key": "env", "Value": "prod"}])["TopicArn"]

    made = rg.create_group(Name="prod", ResourceQuery=tag_query("AWS::AllSupported"), Tags={"team": "a"})
    arn = made["Group"]["GroupArn"]
    assert arn.endswith(":group/prod")
    assert error_of(rg.create_group, Name="prod", ResourceQuery=tag_query("AWS::AllSupported")) == "BadRequestException"
    members = rg.list_group_resources(Group=arn)["ResourceIdentifiers"]
    assert sorted(m["ResourceType"] for m in members) == ["AWS::SNS::Topic", "AWS::SQS::Queue"]
    assert topic in [m["ResourceArn"] for m in members]
    only = rg.list_group_resources(GroupName="prod", Filters=[{"Name": "resource-type", "Values": ["AWS::SNS::Topic"]}])
    assert [m["ResourceArn"] for m in only["ResourceIdentifiers"]] == [topic]
    page = rg.search_resources(ResourceQuery=tag_query("AWS::AllSupported"), MaxResults=1)
    rest = rg.search_resources(ResourceQuery=tag_query("AWS::AllSupported"), NextToken=page["NextToken"])
    assert len(page["ResourceIdentifiers"]) == len(rest["ResourceIdentifiers"]) == 1
    unsupported = rg.search_resources(ResourceQuery=tag_query("AWS::EC2::Instance"))
    assert unsupported["QueryErrors"][0]["ErrorCode"] == "RESOURCE_TYPE_NOT_SUPPORTED"

    rg.update_group_query(GroupName="prod", ResourceQuery=tag_query("AWS::SQS::Queue", env="dev"))
    assert "dev" in rg.get_group_query(Group="prod")["GroupQuery"]["ResourceQuery"]["Query"]
    assert rg.list_group_resources(Group="prod")["ResourceIdentifiers"][0]["ResourceArn"].endswith(":scratch")

    rg.update_group(Group="prod", Description="live", Criticality=3)
    assert rg.get_group(GroupName="prod")["Group"]["Description"] == "live"
    assert rg.list_groups(Filters=[{"Name": "criticality", "Values": ["3"]}])["GroupIdentifiers"][0]["GroupName"] == "prod"
    assert rg.get_tags(Arn=arn)["Tags"] == {"team": "a"}
    rg.tag(Arn=arn, Tags={"cost": "1"})
    rg.untag(Arn=arn, Keys=["team"])
    assert rg.get_tags(Arn=arn)["Tags"] == {"cost": "1"}
    rg.delete_group(Group="prod")
    assert error_of(rg.get_group, GroupName="prod") == "NotFoundException"


def test_service_configuration(sandbox):
    rg = client(sandbox, "resource-groups")
    pool = [{"Type": "AWS::EC2::CapacityReservationPool"}]
    rg.create_group(Name="pool", Configuration=pool)
    assert rg.get_group_configuration(Group="pool")["GroupConfiguration"]["Status"] == "UPDATE_COMPLETE"
    rg.put_group_configuration(Group="pool", Configuration=pool + [{"Type": "AWS::ResourceGroups::Generic"}])
    assert len(rg.get_group_configuration(Group="pool")["GroupConfiguration"]["Configuration"]) == 2
    assert error_of(rg.get_group_query, GroupName="pool") == "BadRequestException"
    assert rg.list_groups()["Groups"][0]["Name"] == "pool"
