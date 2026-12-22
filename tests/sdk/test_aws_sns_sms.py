# verifies(L2): aws/sns: Publish, SetSMSAttributes, GetSMSAttributes, CheckIfPhoneNumberIsOptedOut, OptInPhoneNumber
import json
import urllib.request

import boto3
import pytest
from botocore.exceptions import ClientError


def client(url):
    return boto3.client("sns", endpoint_url=url, region_name="us-east-1", aws_access_key_id="test",
                        aws_secret_access_key="test")


def mailbox(url):
    return json.load(urllib.request.urlopen(f"{url}/_mcle/mailbox?channel=sms"))


def code(e):
    return e.value.response["Error"]["Code"]


def test_text_messages(mcle):
    sns = client(mcle)
    sns.set_sms_attributes(attributes={"DefaultSMSType": "Transactional", "DefaultSenderID": "Shop",
                                       "MonthlySpendLimit": "1"})
    assert sns.get_sms_attributes()["attributes"]["DefaultSenderID"] == "Shop"
    assert sns.get_sms_attributes(attributes=["DefaultSMSType"])["attributes"] == {"DefaultSMSType": "Transactional"}
    with pytest.raises(ClientError) as e:
        sns.set_sms_attributes(attributes={"DefaultSMSType": "Loud"})
    assert code(e) == "InvalidParameter"
    with pytest.raises(ClientError) as e:
        sns.set_sms_attributes(attributes={"UsageReportS3Bucket": "b"})
    assert code(e) == "NotImplementedException"

    number = "+15550100199"
    assert sns.check_if_phone_number_is_opted_out(phoneNumber=number)["isOptedOut"] is False
    sns.opt_in_phone_number(phoneNumber=number)
    sent = sns.publish(PhoneNumber=number, Message="code 123", MessageAttributes={
        "AWS.SNS.SMS.SMSType": {"DataType": "String", "StringValue": "Promotional"}})
    (row,) = [r for r in mailbox(mcle) if r["id"] == sent["MessageId"]]
    assert (row["channel"], row["service"], row["from"], row["to"], row["text"]) == (
        "sms", "sns", "Shop", [number], "code 123")

    for bad in ({"PhoneNumber": "555", "Message": "x"}, {"PhoneNumber": number, "Message": "x" * 1601},
                {"PhoneNumber": number, "TopicArn": "arn:aws:sns:us-east-1:000000000000:t", "Message": "x"}):
        with pytest.raises(ClientError) as e:
            sns.publish(**bad)
        assert code(e) == "InvalidParameter"


def test_topic_sms_subscription(mcle):
    sns = client(mcle)
    topic = sns.create_topic(Name="sms-alerts")["TopicArn"]
    sns.subscribe(TopicArn=topic, Protocol="sms", Endpoint="+15550100200")
    sent = sns.publish(TopicArn=topic, Message="alert")
    (row,) = [r for r in mailbox(mcle) if r["id"].startswith(sent["MessageId"])]
    assert row["to"] == ["+15550100200"] and row["text"] == "alert"


def test_mailbox_is_per_sandbox_and_cleared_by_reset(mcle):
    def post(path, sandbox):
        request = urllib.request.Request(f"{mcle}{path}", method="POST", headers={"x-mcle-sandbox": sandbox})
        return urllib.request.urlopen(request).status

    def rows(sandbox):
        request = urllib.request.Request(f"{mcle}/_mcle/mailbox", headers={"x-mcle-sandbox": sandbox})
        return json.load(urllib.request.urlopen(request))

    sns = client(mcle)
    sns.meta.events.register("before-sign.sns", lambda request, **_: request.headers.add_header(
        "x-mcle-sandbox", "sms-one"))
    sns.publish(PhoneNumber="+15550100201", Message="one")
    assert [r["text"] for r in rows("sms-one")] == ["one"]
    assert rows("sms-two") == []
    post("/_mcle/reset", "sms-one")
    assert rows("sms-one") == []
