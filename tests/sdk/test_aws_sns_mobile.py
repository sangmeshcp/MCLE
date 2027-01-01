# verifies(L2): aws/sns: CreatePlatformApplication, GetPlatformApplicationAttributes, SetPlatformApplicationAttributes, ListPlatformApplications, DeletePlatformApplication
# verifies(L2): aws/sns: CreatePlatformEndpoint, GetEndpointAttributes, SetEndpointAttributes, ListEndpointsByPlatformApplication, DeleteEndpoint, ListPhoneNumbersOptedOut
# verifies(L1): aws/sns: PutDataProtectionPolicy, GetDataProtectionPolicy
import json
import urllib.request

import boto3
import pytest
from botocore.exceptions import ClientError


def code(call):
    with pytest.raises(ClientError) as e:
        call()
    return e.value.response["Error"]["Code"]


def clients(sandbox):
    url, sb = sandbox
    kw = dict(endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"], aws_secret_access_key="x")
    return url, sb, boto3.client("sns", **kw), boto3.client("sqs", **kw)


def test_mobile_push(sandbox):
    url, sb, sns, sqs = clients(sandbox)
    queue = sqs.create_queue(QueueName="events")["QueueUrl"]
    queue_arn = sqs.get_queue_attributes(QueueUrl=queue, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]
    events = sns.create_topic(Name="endpoint-events")["TopicArn"]
    sns.subscribe(TopicArn=events, Protocol="sqs", Endpoint=queue_arn)

    app = sns.create_platform_application(Name="shop", Platform="GCM", Attributes={"PlatformCredential": "k"})["PlatformApplicationArn"]
    sns.set_platform_application_attributes(PlatformApplicationArn=app, Attributes={"EventEndpointCreated": events})
    got = sns.get_platform_application_attributes(PlatformApplicationArn=app)["Attributes"]
    assert got == {"Enabled": "true", "EventEndpointCreated": events}
    assert [a["PlatformApplicationArn"] for a in sns.list_platform_applications()["PlatformApplications"]] == [app]

    make = lambda **kw: sns.create_platform_endpoint(PlatformApplicationArn=app, Token="device-1", **kw)["EndpointArn"]
    endpoint = make(CustomUserData="ann")
    assert make(CustomUserData="ann") == endpoint
    assert code(lambda: make(CustomUserData="bo")) == "InvalidParameter"
    notice = json.loads(json.loads(sqs.receive_message(QueueUrl=queue, WaitTimeSeconds=5)["Messages"][0]["Body"])["Message"])
    assert notice["EventType"] == "EndpointCreated" and notice["EndpointArn"] == endpoint
    assert sns.get_endpoint_attributes(EndpointArn=endpoint)["Attributes"] == {"Enabled": "true", "CustomUserData": "ann", "Token": "device-1"}
    listed = sns.list_endpoints_by_platform_application(PlatformApplicationArn=app)["Endpoints"]
    assert listed[0]["EndpointArn"] == endpoint and listed[0]["Attributes"]["Token"] == "device-1"

    sns.publish(TargetArn=endpoint, Message=json.dumps({"default": "plain", "GCM": "android"}), MessageStructure="json")
    topic = sns.create_topic(Name="news")["TopicArn"]
    sns.subscribe(TopicArn=topic, Protocol="application", Endpoint=endpoint)
    sns.publish(TopicArn=topic, Message="to all")
    request = urllib.request.Request(f"{url}/_mcle/mailbox", headers={"x-mcle-sandbox": sb["id"]})
    rows = json.load(urllib.request.urlopen(request))
    pushes = [r for r in rows if r["channel"] == "push"]
    assert sorted(p["text"] for p in pushes) == ["android", "to all"]

    sns.set_endpoint_attributes(EndpointArn=endpoint, Attributes={"Enabled": "false"})
    assert code(lambda: sns.publish(TargetArn=endpoint, Message="x")) == "EndpointDisabled"
    sns.delete_endpoint(EndpointArn=endpoint)
    assert code(lambda: sns.get_endpoint_attributes(EndpointArn=endpoint)) == "NotFound"
    sns.delete_platform_application(PlatformApplicationArn=app)
    assert code(lambda: sns.get_platform_application_attributes(PlatformApplicationArn=app)) == "NotFound"
    assert sns.list_phone_numbers_opted_out()["phoneNumbers"] == []


def test_data_protection_policy(sandbox):
    _, _, sns, _ = clients(sandbox)
    statement = {"Sid": "a", "DataDirection": "Inbound", "Principal": ["*"],
                 "DataIdentifier": ["arn:aws:dataprotection::aws:data-identifier/EmailAddress"],
                 "Operation": {"Audit": {"SampleRate": "99", "FindingsDestination": {}}}}
    policy = json.dumps({"Name": "p", "Version": "2021-06-01", "Statement": [statement]})
    topic = sns.create_topic(Name="guarded", DataProtectionPolicy=policy)["TopicArn"]
    assert sns.get_data_protection_policy(ResourceArn=topic)["DataProtectionPolicy"] == policy
    deny = json.dumps({"Name": "p", "Version": "2021-06-01", "Statement": [{**statement, "Operation": {"Deny": {}}}]})
    assert code(lambda: sns.put_data_protection_policy(ResourceArn=topic, DataProtectionPolicy=deny)) == "InvalidParameter"
    assert code(lambda: sns.create_topic(Name="refused", DataProtectionPolicy=deny)) == "InvalidParameter"
    assert not [t for t in sns.list_topics()["Topics"] if t["TopicArn"].endswith(":refused")]
