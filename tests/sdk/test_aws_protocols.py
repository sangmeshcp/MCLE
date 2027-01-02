# verifies(L1): aws/sns: CreateTopic, GetTopicAttributes, ListTopics, DeleteTopic
# verifies(L1): aws/lambda: CreateFunction, GetFunction, GetFunctionConfiguration, ListFunctions, UpdateFunctionConfiguration, DeleteFunction
# verifies(L1): aws/ec2: CreateVpc, DescribeVpcs, DeleteVpc
# verifies(L1): aws/s3: CreateBucket, HeadBucket, ListBuckets, DeleteBucket
import boto3
import pytest
from botocore.exceptions import ClientError


def client(mcle, name):
    return boto3.client(name, endpoint_url=mcle, region_name="us-east-1",
                        aws_access_key_id="AKIDEXAMPLE", aws_secret_access_key="secret")


def test_sns_topics_aws_query(mcle):
    sns = client(mcle, "sns")
    arn = sns.create_topic(Name="t1", Attributes={"DisplayName": "Topic One"})["TopicArn"]
    assert arn == "arn:aws:sns:us-east-1:000000000000:t1"
    attrs = sns.get_topic_attributes(TopicArn=arn)["Attributes"]
    assert attrs["TopicArn"] == arn and attrs["DisplayName"] == "Topic One"
    assert {"TopicArn": arn} in sns.list_topics()["Topics"]
    sns.delete_topic(TopicArn=arn)
    with pytest.raises(ClientError) as e:
        sns.get_topic_attributes(TopicArn=arn)
    assert e.value.response["Error"]["Code"] == "NotFound"


def test_lambda_functions_rest_json(mcle):
    lam = client(mcle, "lambda")
    f = lam.create_function(FunctionName="fn1", Runtime="python3.12", Role="arn:aws:iam::000000000000:role/r",
                            Handler="app.handler", Code={"ZipFile": b"PK\x05\x06" + bytes(18)})
    assert f["ResponseMetadata"]["HTTPStatusCode"] == 201
    assert f["FunctionArn"] == "arn:aws:lambda:us-east-1:000000000000:function:fn1" and f["State"] == "Active"
    assert lam.get_function(FunctionName="fn1")["Configuration"]["Runtime"] == "python3.12"
    lam.update_function_configuration(FunctionName="fn1", MemorySize=256)
    assert lam.get_function_configuration(FunctionName="fn1")["MemorySize"] == 256
    assert [x["FunctionName"] for x in lam.list_functions()["Functions"]] == ["fn1"]
    lam.delete_function(FunctionName="fn1")
    with pytest.raises(ClientError) as e:
        lam.get_function(FunctionName="fn1")
    assert e.value.response["Error"]["Code"] == "ResourceNotFoundException"


def test_ec2_vpcs_ec2_query(mcle):
    ec2 = client(mcle, "ec2")
    vpc = ec2.create_vpc(CidrBlock="10.0.0.0/16")["Vpc"]
    assert vpc["VpcId"].startswith("vpc-") and vpc["CidrBlock"] == "10.0.0.0/16" and vpc["State"] == "available"
    assert vpc["VpcId"] in [v["VpcId"] for v in ec2.describe_vpcs()["Vpcs"]]
    ec2.delete_vpc(VpcId=vpc["VpcId"])
    with pytest.raises(ClientError) as e:
        ec2.delete_vpc(VpcId=vpc["VpcId"])
    assert e.value.response["Error"]["Code"] == "InvalidVpcID.NotFound"


def test_s3_buckets_rest_xml(mcle):
    s3 = client(mcle, "s3")
    s3.create_bucket(Bucket="b1")
    s3.create_bucket(Bucket="b2", CreateBucketConfiguration={"LocationConstraint": "eu-west-1"})
    s3.head_bucket(Bucket="b1")
    buckets = [b for b in s3.list_buckets()["Buckets"] if b["Name"] in ("b1", "b2")]
    assert [b["Name"] for b in buckets] == ["b1", "b2"] and buckets[0]["CreationDate"].year >= 2026
    with pytest.raises(ClientError) as e:
        s3.create_bucket(Bucket="b1")
    assert e.value.response["Error"]["Code"] == "BucketAlreadyOwnedByYou"
    s3.delete_bucket(Bucket="b1")
    with pytest.raises(ClientError) as e:
        s3.head_bucket(Bucket="b1")
    assert e.value.response["Error"]["Code"] == "404"
    with pytest.raises(ClientError) as e:
        s3.delete_bucket(Bucket="b1")
    assert e.value.response["Error"]["Code"] == "NoSuchBucket"
