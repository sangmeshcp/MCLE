# verifies(L2): aws/iam: GetAccessKeyLastUsed
from test_aws_cloudformation import client


def test_access_key_last_used(sandbox):
    url, sb = sandbox
    iam = client(url, "iam", sb["access_key"])
    iam.create_user(UserName="seen")
    key = iam.create_access_key(UserName="seen")["AccessKey"]
    got = iam.get_access_key_last_used(AccessKeyId=key["AccessKeyId"])
    assert got["UserName"] == "seen"
    assert got["AccessKeyLastUsed"] == {"ServiceName": "N/A", "Region": "N/A"}
    client(url, "sqs", key["AccessKeyId"], key["SecretAccessKey"]).list_queues()
    used = iam.get_access_key_last_used(AccessKeyId=key["AccessKeyId"])["AccessKeyLastUsed"]
    assert used["ServiceName"] == "sqs" and used["Region"] == "us-east-1"
    assert used["LastUsedDate"].year >= 2000
