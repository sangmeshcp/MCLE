# verifies(L2): aws/kafka: CreateCluster, CreateClusterV2, DescribeCluster, DescribeClusterV2, DeleteCluster
# verifies(L2): aws/kafka: GetBootstrapBrokers, ListClusters, ListClustersV2
# verifies(L2): aws/kafka: TagResource, UntagResource, ListTagsForResource
import contextlib
import json
import uuid

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError
from confluent_kafka import Consumer, Producer

from conftest import start

started = contextlib.contextmanager(start)
GROUP = {"instanceType": "kafka.t3.small", "clientSubnets": ["subnet-a", "subnet-b"]}
NODES = {"InstanceType": "kafka.t3.small", "ClientSubnets": ["subnet-a", "subnet-b"]}


def client(url, name="kafka", key="test", secret="x"):
    return boto3.client(name, endpoint_url=url, region_name="us-east-1", aws_access_key_id=key,
                        aws_secret_access_key=secret, config=Config(retries={"max_attempts": 1}))


def create(kafka, name, **extra):
    return kafka.create_cluster(ClusterName=name, KafkaVersion="3.6.0", NumberOfBrokerNodes=2,
                                BrokerNodeGroupInfo=NODES, **extra)


def error_of(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_cluster_brokers_are_the_listener():
    with started() as url:
        kafka = client(url)
        arn = create(kafka, "c", Tags={"a": "1"})["ClusterArn"]
        info = kafka.describe_cluster(ClusterArn=arn)["ClusterInfo"]
        assert info["State"] == "ACTIVE" and info["NumberOfBrokerNodes"] == 2
        assert info["CurrentBrokerSoftwareInfo"]["KafkaVersion"] == "3.6.0"
        brokers = kafka.get_bootstrap_brokers(ClusterArn=arn)["BootstrapBrokerString"]
        topic = f"t{uuid.uuid4().hex[:8]}"
        producer = Producer({"bootstrap.servers": brokers})
        producer.produce(topic, b"via msk")
        assert producer.flush(20) == 0
        consumer = Consumer({"bootstrap.servers": brokers, "group.id": "g", "auto.offset.reset": "earliest"})
        consumer.subscribe([topic])
        messages = []
        for _ in range(200):
            m = consumer.poll(0.1)
            if m is not None and m.error() is None:
                messages.append(m.value())
                break
        consumer.close()
        assert messages == [b"via msk"]

        kafka.tag_resource(ResourceArn=arn, Tags={"b": "2"})
        kafka.untag_resource(ResourceArn=arn, TagKeys=["a"])
        assert kafka.list_tags_for_resource(ResourceArn=arn)["Tags"] == {"b": "2"}
        v2 = kafka.create_cluster_v2(ClusterName="d", Provisioned={
            "KafkaVersion": "3.6.0", "NumberOfBrokerNodes": 2, "BrokerNodeGroupInfo": NODES})["ClusterArn"]
        assert kafka.describe_cluster_v2(ClusterArn=v2)["ClusterInfo"]["Provisioned"]["NumberOfBrokerNodes"] == 2
        assert [c["ClusterName"] for c in kafka.list_clusters()["ClusterInfoList"]] == ["c", "d"]
        assert [c["ClusterType"] for c in kafka.list_clusters_v2()["ClusterInfoList"]] == ["PROVISIONED"] * 2
        assert error_of(create, kafka=kafka, name="c") == "ConflictException"
        kafka.delete_cluster(ClusterArn=arn)
        assert error_of(kafka.describe_cluster, ClusterArn=arn) == "NotFoundException"


def test_unsupported_settings_and_no_listener():
    with started({"MCLE_NO_KAFKA": "true"}) as url:
        kafka = client(url)
        for extra in [
            {"ClientAuthentication": {"Sasl": {"Iam": {"Enabled": True}}}},
            {"LoggingInfo": {"BrokerLogs": {"S3": {"Enabled": True, "Bucket": "b"}}}},
            {"ConfigurationInfo": {"Arn": "a", "Revision": 1}},
        ]:
            assert error_of(create, kafka=kafka, name="c", **extra) == "BadRequestException"
        assert error_of(kafka.create_cluster_v2, ClusterName="s", Serverless={
            "VpcConfigs": [{"SubnetIds": ["a"]}]}) == "BadRequestException"
        arn = create(kafka, "c")["ClusterArn"]
        assert error_of(kafka.get_bootstrap_brokers, ClusterArn=arn) == "ServiceUnavailableException"


def test_names_under_enforce():
    with started({"MCLE_IAM": "enforce"}) as url:
        iam, admin = client(url, "iam"), client(url)
        iam.create_user(UserName="u")
        key = iam.create_access_key(UserName="u")["AccessKey"]
        cluster = "arn:aws:kafka:us-east-1:000000000000:cluster/app-"
        iam.put_user_policy(UserName="u", PolicyName="p", PolicyDocument=json.dumps({
            "Version": "2012-10-17", "Statement": [
                {"Effect": "Allow", "Action": "kafka:*", "Resource": cluster + "*"},
                {"Effect": "Deny", "Action": "kafka:DeleteCluster", "Resource": cluster + "locked/*"}]}))
        user = client(url, key=key["AccessKeyId"], secret=key["SecretAccessKey"])
        mine = create(user, "app-1")["ClusterArn"]
        locked = create(user, "app-locked")["ClusterArn"]
        other = create(admin, "web")["ClusterArn"]
        assert error_of(create, kafka=user, name="web-2") == "AccessDeniedException"
        assert user.describe_cluster(ClusterArn=mine)
        assert error_of(user.describe_cluster, ClusterArn=other) == "AccessDeniedException"
        assert error_of(user.delete_cluster, ClusterArn=locked) == "AccessDeniedException"
        user.delete_cluster(ClusterArn=mine)
