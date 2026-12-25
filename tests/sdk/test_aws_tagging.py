# verifies(L2): aws/tagging: GetResources, GetTagKeys, GetTagValues, TagResources, UntagResources
# verifies(L2): aws/dynamodb: UntagResource
# verifies(L2): aws/events: UntagResource
# verifies(L2): aws/logs: UntagResource
# verifies(L2): aws/sns: UntagResource
# verifies(L2): aws/sqs: UntagQueue
# verifies(L2): aws/secretsmanager: TagResource, UntagResource
import contextlib
import json

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

from conftest import start

started = contextlib.contextmanager(start)


def client(url, name, key="test", secret="x"):
    return boto3.client(name, endpoint_url=url, region_name="us-east-1", aws_access_key_id=key,
                        aws_secret_access_key=secret,
                        config=Config(inject_host_prefix=False, retries={"max_attempts": 1}))


def everything(url):
    """One resource of each covered service, untagged."""
    c = lambda n: client(url, n)
    arns = {}
    c("s3").create_bucket(Bucket="tagged")
    arns["s3"] = "arn:aws:s3:::tagged"
    queue = c("sqs").create_queue(QueueName="q")["QueueUrl"]
    arns["sqs"] = c("sqs").get_queue_attributes(QueueUrl=queue, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]
    arns["sns"] = c("sns").create_topic(Name="t")["TopicArn"]
    c("dynamodb").create_table(TableName="d", BillingMode="PAY_PER_REQUEST",
                               KeySchema=[{"AttributeName": "k", "KeyType": "HASH"}],
                               AttributeDefinitions=[{"AttributeName": "k", "AttributeType": "S"}])
    arns["dynamodb"] = c("dynamodb").describe_table(TableName="d")["Table"]["TableArn"]
    c("kinesis").create_stream(StreamName="k", ShardCount=1)
    arns["kinesis"] = c("kinesis").describe_stream(StreamName="k")["StreamDescription"]["StreamARN"]
    arns["secretsmanager"] = c("secretsmanager").create_secret(Name="s", SecretString="v")["ARN"]
    arns["kms"] = c("kms").create_key()["KeyMetadata"]["Arn"]
    arns["lambda"] = c("lambda").create_function(
        FunctionName="f", Runtime="python3.12", Role="arn:aws:iam::000000000000:role/r", Handler="a.h",
        Code={"ZipFile": b"PK\x05\x06" + bytes(18)})["FunctionArn"]
    arns["states"] = c("stepfunctions").create_state_machine(
        name="m", roleArn="arn:aws:iam::000000000000:role/r",
        definition=json.dumps({"StartAt": "a", "States": {"a": {"Type": "Succeed"}}}))["stateMachineArn"]
    arns["events"] = c("events").put_rule(Name="r", EventPattern='{"source":["x"]}')["RuleArn"]
    c("logs").create_log_group(logGroupName="g")
    arns["logs"] = "arn:aws:logs:us-east-1:000000000000:log-group:g"
    c("scheduler").create_schedule_group(Name="g")
    arns["scheduler"] = c("scheduler").get_schedule_group(Name="g")["Arn"]
    arns["kafka"] = c("kafka").create_cluster(
        ClusterName="c", KafkaVersion="3.6.0", NumberOfBrokerNodes=1,
        BrokerNodeGroupInfo={"InstanceType": "kafka.t3.small", "ClientSubnets": ["a"]})["ClusterArn"]
    arns["firehose"] = c("firehose").create_delivery_stream(
        DeliveryStreamName="h", ExtendedS3DestinationConfiguration={
            "RoleARN": "arn:aws:iam::000000000000:role/r", "BucketARN": arns["s3"]})["DeliveryStreamARN"]
    arns["pipes"] = c("pipes").create_pipe(Name="p", Source=arns["sqs"], Target=arns["sns"], DesiredState="STOPPED",
                                           RoleArn="arn:aws:iam::000000000000:role/r")["Arn"]
    return arns


def found(tagging, **kwargs):
    out = []
    for page in tagging.get_paginator("get_resources").paginate(**kwargs):
        out += page["ResourceTagMappingList"]
    return {r["ResourceARN"]: {t["Key"]: t["Value"] for t in r["Tags"]} for r in out}


def test_tags_of_every_covered_service():
    with started() as url:
        tagging = client(url, "resourcegroupstaggingapi")
        arns = everything(url)
        assert found(tagging) == {}
        values = sorted(arns.values())
        out = tagging.tag_resources(ResourceARNList=values[:8], Tags={"env": "dev", "team": "a"})
        assert out["FailedResourcesMap"] == {}
        out = tagging.tag_resources(ResourceARNList=values[8:], Tags={"env": "dev", "team": "a"})
        assert out["FailedResourcesMap"] == {}
        assert found(tagging) == {arn: {"env": "dev", "team": "a"} for arn in values}
        assert found(tagging, ResourcesPerPage=2) == found(tagging)
        tagging.tag_resources(ResourceARNList=[arns["sqs"]], Tags={"env": "prod"})
        assert list(found(tagging, TagFilters=[{"Key": "env", "Values": ["prod"]}])) == [arns["sqs"]]
        assert list(found(tagging, ResourceTypeFilters=["dynamodb:table", "sns"])) == [arns["dynamodb"], arns["sns"]]
        assert list(found(tagging, ResourceARNList=[arns["kms"]])) == [arns["kms"]]
        assert tagging.get_tag_keys()["TagKeys"] == ["env", "team"]
        assert tagging.get_tag_values(Key="env")["TagValues"] == ["dev", "prod"]
        for start_at in range(0, len(values), 20):
            out = tagging.untag_resources(ResourceARNList=values[start_at:start_at + 20], TagKeys=["env", "team"])
            assert out["FailedResourcesMap"] == {}
        assert found(tagging) == {}

        failed = tagging.tag_resources(ResourceARNList=["arn:aws:ec2:us-east-1:000000000000:instance/i-1",
                                                        arns["sns"] + "-missing"], Tags={"a": "1"})
        assert len(failed["FailedResourcesMap"]) == 2
        with pytest.raises(ClientError) as e:
            tagging.get_resources(ResourceTypeFilters=["ec2:instance"])
        assert e.value.response["Error"]["Code"] == "InvalidParameterException"


def test_permissions_under_enforce():
    with started({"MCLE_IAM": "enforce"}) as url:
        iam, sqs, sns = client(url, "iam"), client(url, "sqs"), client(url, "sns")
        queue = sqs.create_queue(QueueName="q", tags={"a": "1"})["QueueUrl"]
        arn = sqs.get_queue_attributes(QueueUrl=queue, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]
        topic = sns.create_topic(Name="t")["TopicArn"]
        iam.create_user(UserName="u")
        key = iam.create_access_key(UserName="u")["AccessKey"]
        iam.put_user_policy(UserName="u", PolicyName="p", PolicyDocument=json.dumps({
            "Version": "2012-10-17", "Statement": [
                {"Effect": "Allow", "Action": ["tag:GetResources", "tag:TagResources"], "Resource": "*"},
                {"Effect": "Allow", "Action": "sqs:TagQueue", "Resource": arn},
                {"Effect": "Deny", "Action": "tag:GetTagKeys", "Resource": "*"}]}))
        user = client(url, "resourcegroupstaggingapi", key["AccessKeyId"], key["SecretAccessKey"])
        # Reading needs only the tagging permission; writing needs the service's too.
        assert arn in found(user)
        out = user.tag_resources(ResourceARNList=[arn, topic], Tags={"b": "2"})["FailedResourcesMap"]
        assert list(out) == [topic] and out[topic]["ErrorCode"] == "AccessDeniedException"
        for call, args in [(user.get_tag_keys, {}), (user.untag_resources, {"ResourceARNList": [arn], "TagKeys": ["a"]})]:
            with pytest.raises(ClientError) as e:
                call(**args)
            assert e.value.response["Error"]["Code"] == "AccessDeniedException"


def elsewhere(arn):
    """ARNs that differ from `arn` in region or account only, or in the shape of the resource part."""
    head = arn.split(":", 5)
    partition, service, region, account, resource = head[1], head[2], head[3], head[4], head[5]
    join = lambda r=region, a=account, x=resource, p=partition: f"arn:{p}:{service}:{r}:{a}:{x}"
    kind, sep, name = next(((*resource.partition(s),) for s in "/:" if s in resource), ("", "", resource))
    out = [join(r="eu-west-1"), join(a="111111111111"), join(p="aws-cn"),
           join(x=resource + "/extra"), join(x=resource + ":extra")]
    if sep:
        out += [join(x=name), join(x=f"other{sep}{name}"), join(x=f"extra{sep}{resource}")]
    else:
        out += [join(x=f"other/{name}"), join(x=f"other:{name}")]
    return out


def test_only_the_named_resource_is_changed():
    with started() as url:
        tagging = client(url, "resourcegroupstaggingapi")
        arns = everything(url)
        mine = sorted(a for s, a in arns.items() if s != "s3")
        for start_at in range(0, len(mine), 20):
            tagging.tag_resources(ResourceARNList=mine[start_at:start_at + 20], Tags={"env": "dev"})
        tagging.tag_resources(ResourceARNList=[arns["s3"]], Tags={"env": "dev"})
        before = found(tagging)
        assert len(before) >= len(arns) - 1
        for arn in mine + [arns["s3"]]:
            if arn == arns["s3"]:
                wrong = ["arn:aws:s3:eu-west-1::tagged", "arn:aws:s3::111111111111:tagged",
                         arn + "/key", "arn:aws:s3:::x/tagged"]
            else:
                wrong = elsewhere(arn)
            for call, args in [(tagging.tag_resources, {"Tags": {"stray": "1"}}),
                               (tagging.untag_resources, {"TagKeys": ["env"]})]:
                failed = call(ResourceARNList=wrong[:20], **args)["FailedResourcesMap"]
                assert sorted(failed) == sorted(set(wrong)), arn
                for other in wrong[:3]:
                    assert failed[other]["ErrorCode"] == "InvalidParameterException", failed[other]
        assert found(tagging) == before


def untagging(url):
    """Each service's own tag and untag calls: (action, ARN, tag, untag, read the keys)."""
    c = lambda n: client(url, n)
    arns = everything(url)
    pairs = [{"Key": "a", "Value": "1"}, {"Key": "b", "Value": "2"}]
    both = {"a": "1", "b": "2"}
    queue = c("sqs").get_queue_url(QueueName="q")["QueueUrl"]
    keys = lambda tags: sorted(t["Key"] for t in tags)
    ddb, events, logs, sns, sqs, sm = (c(n) for n in
                                       ["dynamodb", "events", "logs", "sns", "sqs", "secretsmanager"])
    out = {
        "dynamodb:UntagResource": (
            arns["dynamodb"],
            lambda x: x.tag_resource(ResourceArn=arns["dynamodb"], Tags=pairs),
            lambda x: x.untag_resource(ResourceArn=arns["dynamodb"], TagKeys=["a", "none"]),
            lambda: keys(ddb.list_tags_of_resource(ResourceArn=arns["dynamodb"])["Tags"]), "dynamodb"),
        "events:UntagResource": (
            arns["events"],
            lambda x: x.tag_resource(ResourceARN=arns["events"], Tags=pairs),
            lambda x: x.untag_resource(ResourceARN=arns["events"], TagKeys=["a", "none"]),
            lambda: keys(events.list_tags_for_resource(ResourceARN=arns["events"])["Tags"]), "events"),
        "logs:UntagResource": (
            arns["logs"],
            lambda x: x.tag_resource(resourceArn=arns["logs"], tags=both),
            lambda x: x.untag_resource(resourceArn=arns["logs"], tagKeys=["a", "none"]),
            lambda: sorted(logs.list_tags_for_resource(resourceArn=arns["logs"])["tags"]), "logs"),
        "sns:UntagResource": (
            arns["sns"],
            lambda x: x.tag_resource(ResourceArn=arns["sns"], Tags=pairs),
            lambda x: x.untag_resource(ResourceArn=arns["sns"], TagKeys=["a", "none"]),
            lambda: keys(sns.list_tags_for_resource(ResourceArn=arns["sns"])["Tags"]), "sns"),
        "sqs:UntagQueue": (
            arns["sqs"],
            lambda x: x.tag_queue(QueueUrl=queue, Tags=both),
            lambda x: x.untag_queue(QueueUrl=queue, TagKeys=["a", "none"]),
            lambda: sorted(sqs.list_queue_tags(QueueUrl=queue).get("Tags", {})), "sqs"),
        "secretsmanager:UntagResource": (
            arns["secretsmanager"],
            lambda x: x.tag_resource(SecretId=arns["secretsmanager"], Tags=pairs),
            lambda x: x.untag_resource(SecretId="s", TagKeys=["a", "none"]),
            lambda: keys(sm.describe_secret(SecretId="s").get("Tags", [])), "secretsmanager"),
    }
    return out


def test_services_untag():
    with started() as url:
        for action, (_, tag, untag, read, service) in untagging(url).items():
            mine = client(url, service)
            tag(mine)
            assert read() == ["a", "b"], action
            untag(mine)
            assert read() == ["b"], action


def test_untag_permissions_under_enforce():
    with started({"MCLE_IAM": "enforce"}) as url:
        iam = client(url, "iam")
        iam.create_role(RoleName="r", AssumeRolePolicyDocument=json.dumps({
            "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "sts:AssumeRole", "Principal": {
                "Service": ["lambda.amazonaws.com", "states.amazonaws.com", "firehose.amazonaws.com",
                            "pipes.amazonaws.com"]}}]}))
        cases = untagging(url)
        for n, (action, (arn, tag, untag, read, service)) in enumerate(cases.items()):
            iam.create_user(UserName=f"u{n}")
            key = iam.create_access_key(UserName=f"u{n}")["AccessKey"]
            user = client(url, service, key["AccessKeyId"], key["SecretAccessKey"])
            tag(client(url, service))

            def allow(resource, *more):
                iam.put_user_policy(UserName=f"u{n}", PolicyName="p", PolicyDocument=json.dumps({
                    "Version": "2012-10-17",
                    "Statement": [{"Effect": "Allow", "Action": action, "Resource": resource}, *more]}))

            def denied():
                with pytest.raises(ClientError) as e:
                    untag(user)
                assert e.value.response["Error"]["Code"].startswith(("AccessDenied", "AuthorizationError")), e.value
                assert read() == ["a", "b"], action

            allow(arn + "-sibling")
            denied()
            allow(arn, {"Effect": "Deny", "Action": action, "Resource": arn})
            denied()
            allow(arn)
            untag(user)
            assert read() == ["b"], action
