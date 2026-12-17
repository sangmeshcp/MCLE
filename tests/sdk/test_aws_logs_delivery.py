# verifies(L2): aws/logs: PutDeliverySource, GetDeliverySource, DescribeDeliverySources, DeleteDeliverySource
# verifies(L2): aws/logs: PutDeliveryDestination, GetDeliveryDestination, DescribeDeliveryDestinations, DeleteDeliveryDestination
# verifies(L2): aws/logs: PutDeliveryDestinationPolicy, GetDeliveryDestinationPolicy, DeleteDeliveryDestinationPolicy
# verifies(L2): aws/logs: CreateDelivery, GetDelivery, DescribeDeliveries, UpdateDeliveryConfiguration, DeleteDelivery
import json

import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def logs(sandbox):
    url, sb = sandbox
    return boto3.client("logs", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(fn, **kw):
    with pytest.raises(ClientError) as e:
        fn(**kw)
    return e.value.response["Error"]["Code"]


SRC_ARN = "arn:aws:cloudfront::000000000000:distribution/E123"
BUCKET = "arn:aws:s3:::deliveries"


def setup_pair(logs, src="src", dst="dst"):
    s = logs.put_delivery_source(name=src, resourceArn=SRC_ARN, logType="ACCESS_LOGS")["deliverySource"]
    d = logs.put_delivery_destination(name=dst, deliveryDestinationConfiguration={
        "destinationResourceArn": BUCKET})["deliveryDestination"]
    return s, d


def test_delivery_sources(logs):
    s = logs.put_delivery_source(name="src", resourceArn=SRC_ARN, logType="ACCESS_LOGS",
                                 tags={"a": "1"})["deliverySource"]
    assert s["name"] == "src" and s["logType"] == "ACCESS_LOGS" and s["service"] == "cloudfront"
    assert s["resourceArns"] == [SRC_ARN] and s["arn"].endswith(":delivery-source:src")
    assert logs.get_delivery_source(name="src")["deliverySource"] == s
    logs.put_delivery_source(name="other", resourceArn=SRC_ARN, logType="ACCESS_LOGS")
    names = [x["name"] for x in logs.describe_delivery_sources()["deliverySources"]]
    assert names == ["other", "src"]
    assert logs.list_tags_for_resource(resourceArn=s["arn"])["tags"] == {"a": "1"}
    logs.tag_resource(resourceArn=s["arn"], tags={"b": "2"})
    assert logs.list_tags_for_resource(resourceArn=s["arn"])["tags"] == {"a": "1", "b": "2"}

    logs.delete_delivery_source(name="src")
    assert code(logs.get_delivery_source, name="src") == "ResourceNotFoundException"
    assert code(logs.delete_delivery_source, name="src") == "ResourceNotFoundException"
    assert [x["name"] for x in logs.describe_delivery_sources()["deliverySources"]] == ["other"]


def test_delivery_destinations_and_policy(logs):
    d = logs.put_delivery_destination(name="dst", outputFormat="json", deliveryDestinationConfiguration={
        "destinationResourceArn": BUCKET})["deliveryDestination"]
    assert d["deliveryDestinationType"] == "S3" and d["outputFormat"] == "json"
    assert d["arn"].endswith(":delivery-destination:dst")
    assert logs.get_delivery_destination(name="dst")["deliveryDestination"] == d
    fh = logs.put_delivery_destination(name="fh", deliveryDestinationConfiguration={
        "destinationResourceArn": "arn:aws:firehose:us-east-1:000000000000:deliverystream/s"})["deliveryDestination"]
    assert fh["deliveryDestinationType"] == "FH"
    assert [x["name"] for x in logs.describe_delivery_destinations()["deliveryDestinations"]] == ["dst", "fh"]

    assert "policy" not in logs.get_delivery_destination_policy(deliveryDestinationName="dst")
    policy = json.dumps({"Version": "2012-10-17", "Statement": [{
        "Effect": "Allow", "Principal": {"AWS": "111111111111"}, "Action": "logs:CreateDelivery", "Resource": d["arn"]}]})
    logs.put_delivery_destination_policy(deliveryDestinationName="dst", deliveryDestinationPolicy=policy)
    got = logs.get_delivery_destination_policy(deliveryDestinationName="dst")["policy"]
    assert got["deliveryDestinationPolicy"] == policy
    logs.delete_delivery_destination_policy(deliveryDestinationName="dst")
    assert "policy" not in logs.get_delivery_destination_policy(deliveryDestinationName="dst")
    assert code(logs.put_delivery_destination_policy, deliveryDestinationName="nope",
                deliveryDestinationPolicy=policy) == "ResourceNotFoundException"
    assert code(logs.get_delivery_destination_policy, deliveryDestinationName="nope") == "ResourceNotFoundException"

    logs.delete_delivery_destination(name="fh")
    assert code(logs.get_delivery_destination, name="fh") == "ResourceNotFoundException"
    assert code(logs.delete_delivery_destination, name="fh") == "ResourceNotFoundException"


def test_delivery_lifecycle(logs):
    s, d = setup_pair(logs)
    dv = logs.create_delivery(deliverySourceName="src", deliveryDestinationArn=d["arn"],
                              recordFields=["date", "time"], fieldDelimiter="\t",
                              s3DeliveryConfiguration={"suffixPath": "/x", "enableHiveCompatiblePath": False},
                              tags={"k": "v"})["delivery"]
    assert dv["id"] and dv["deliverySourceName"] == "src" and dv["deliveryDestinationType"] == "S3"
    assert dv["recordFields"] == ["date", "time"] and dv["fieldDelimiter"] == "\t"
    assert logs.get_delivery(id=dv["id"])["delivery"] == dv
    assert [x["id"] for x in logs.describe_deliveries()["deliveries"]] == [dv["id"]]
    assert logs.list_tags_for_resource(resourceArn=dv["arn"])["tags"] == {"k": "v"}

    assert code(logs.create_delivery, deliverySourceName="src", deliveryDestinationArn=d["arn"]) == "ConflictException"
    assert code(logs.create_delivery, deliverySourceName="nope", deliveryDestinationArn=d["arn"]) == "ResourceNotFoundException"
    assert code(logs.create_delivery, deliverySourceName="src",
                deliveryDestinationArn=d["arn"] + "x") == "ResourceNotFoundException"

    logs.update_delivery_configuration(id=dv["id"], recordFields=["date"], fieldDelimiter=",")
    upd = logs.get_delivery(id=dv["id"])["delivery"]
    assert upd["recordFields"] == ["date"] and upd["fieldDelimiter"] == ","
    assert code(logs.update_delivery_configuration, id="nope", recordFields=["a"]) == "ResourceNotFoundException"

    assert code(logs.delete_delivery_source, name="src") == "ConflictException"
    assert code(logs.delete_delivery_destination, name="dst") == "ConflictException"

    logs.delete_delivery(id=dv["id"])
    assert code(logs.get_delivery, id=dv["id"]) == "ResourceNotFoundException"
    assert code(logs.delete_delivery, id=dv["id"]) == "ResourceNotFoundException"
    assert logs.describe_deliveries()["deliveries"] == []
    logs.delete_delivery_source(name="src")
    logs.delete_delivery_destination(name="dst")
