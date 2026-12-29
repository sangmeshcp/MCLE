# verifies(L1): azure/smsdata: Sms_Send
"""Communication Services SMS, captured in the mailbox. Its SDK is not a test dependency, so the
request is the one the data plane specifies."""
import uuid

import requests

from azure_iam import ARM, SUB, Enforced, https  # noqa: F401
from test_azure_rbac_resources import principal


def send(url, **body):
    return requests.post(f"{url}/sms?api-version=2026-01-23", json=body, timeout=30,
                         headers={"authorization": "HMAC-SHA256 SignedHeaders=x&Signature=y",
                                  "x-ms-client-request-id": str(uuid.uuid4())})


def captured(mcle, sender):
    rows = requests.get(f"{mcle}/_mcle/mailbox", timeout=30).json()
    rows = rows.get("messages", rows) if isinstance(rows, dict) else rows
    return [r for r in rows if r["from"] == sender]


def test_send_is_captured(mcle):
    sender = "+1800" + str(uuid.uuid4().int)[:7]
    repeat = str(uuid.uuid4())
    body = {"from": sender, "message": "hello",
            "smsRecipients": [{"to": "+14255550123", "repeatabilityRequestId": repeat},
                              {"to": "not-a-number"}],
            "smsSendOptions": {"enableDeliveryReport": False, "tag": "t"}}
    first = send(mcle, **body)
    assert first.status_code == 202, first.text
    good, bad = first.json()["value"]
    assert good["successful"] and good["messageId"] and not bad["successful"]
    again = send(mcle, **body).json()["value"][0]
    assert again["messageId"] == good["messageId"] and again["repeatabilityResult"] == "accepted"
    rows = captured(mcle, sender)
    assert len(rows) == 1 and rows[0]["channel"] == "sms", rows
    assert send(mcle, **{**body, "message": ""}).status_code == 400
    assert send(mcle, **{**body, "smsRecipients": []}).status_code == 400


def test_allow_and_deny(https, monkeypatch):
    sender = "+1800" + str(uuid.uuid4().int)[:7]
    body = {"from": sender, "message": "hi", "smsRecipients": [{"to": "+14255550123"}]}
    tokens = {role: principal(https, monkeypatch, f"/subscriptions/{SUB}", role)[0].get_token(ARM).token
              for role in ["Contributor", "Reader"]}
    with Enforced(https[0]):
        for role, status in [("Contributor", 202), ("Reader", 403)]:
            answer = requests.post(f"{https[1]}/sms?api-version=2026-01-23", json=body, timeout=30,
                                   headers={"authorization": "Bearer " + tokens[role],
                                            "x-ms-client-request-id": str(uuid.uuid4())}, verify=https[2])
            assert answer.status_code == status, (role, answer.text)


def test_a_bucket_and_a_container_named_sms(mcle):
    """`/sms` is only a message when it looks like one."""
    s3 = requests.get(f"{mcle}/sms", timeout=30)
    assert "NoSuchBucket" in s3.text or s3.status_code in (403, 404), s3.text
    assert "smsdata" not in s3.text
    blob = requests.get(f"{mcle}/sms/file.txt", timeout=30,
                        headers={"host": "acct.blob.core.windows.net", "x-ms-version": "2025-01-05"})
    assert "ContainerNotFound" in blob.text, blob.text
