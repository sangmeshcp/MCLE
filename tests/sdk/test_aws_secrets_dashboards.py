# verifies(L2): aws/secretsmanager: GetRandomPassword, BatchGetSecretValue
# verifies(L2): aws/cloudwatch: PutDashboard, GetDashboard, ListDashboards, DeleteDashboards
import json
import string

import pytest
from botocore.exceptions import ClientError

from conftest import start
from test_aws_cloudformation import client, code


def test_random_password(sandbox):
    url, sb = sandbox
    sm = client(url, "secretsmanager", sb["access_key"])
    pw = sm.get_random_password()["RandomPassword"]
    assert len(pw) == 32
    for chars in (string.ascii_lowercase, string.ascii_uppercase, string.digits, string.punctuation):
        assert set(pw) & set(chars)
    pw = sm.get_random_password(PasswordLength=200, ExcludePunctuation=True, ExcludeCharacters="abc",
                                ExcludeNumbers=True)["RandomPassword"]
    assert len(pw) == 200 and set(pw) <= set(string.ascii_letters) - set("abc")
    with pytest.raises(ClientError) as e:
        sm.get_random_password(PasswordLength=2)
    assert code(e) == "InvalidParameterException"


def test_batch_get_secret_value(sandbox):
    url, sb = sandbox
    sm = client(url, "secretsmanager", sb["access_key"])
    sm.create_secret(Name="a", SecretString="1")
    sm.create_secret(Name="b", SecretString="2")
    got = sm.batch_get_secret_value(SecretIdList=["a", "b", "none"])
    assert [(v["Name"], v["SecretString"]) for v in got["SecretValues"]] == [("a", "1"), ("b", "2")]
    assert [(x["SecretId"], x["ErrorCode"]) for x in got["Errors"]] == [("none", "ResourceNotFoundException")]
    with pytest.raises(ClientError) as e:
        sm.batch_get_secret_value(Filters=[{"Key": "name", "Values": ["a"]}])
    assert code(e) == "InvalidParameterException"


def test_dashboards(sandbox):
    url, sb = sandbox
    cw = client(url, "cloudwatch", sb["access_key"])
    body = json.dumps({"widgets": [{"type": "text", "properties": {"markdown": "x"}}]})
    assert cw.put_dashboard(DashboardName="ops", DashboardBody=body)["DashboardValidationMessages"] == []
    got = cw.get_dashboard(DashboardName="ops")
    assert got["DashboardBody"] == body and got["DashboardArn"].endswith(":dashboard/ops")
    entry = cw.list_dashboards(DashboardNamePrefix="o")["DashboardEntries"][0]
    assert entry["Size"] == len(body) and entry["LastModified"].year >= 2000
    with pytest.raises(ClientError) as e:
        cw.put_dashboard(DashboardName="bad", DashboardBody="{}")
    assert code(e) == "InvalidParameterInput"
    with pytest.raises(ClientError) as e:
        cw.delete_dashboards(DashboardNames=["ops", "none"])
    assert code(e) == "ResourceNotFound"
    cw.delete_dashboards(DashboardNames=["ops"])
    with pytest.raises(ClientError) as e:
        cw.get_dashboard(DashboardName="ops")
    assert code(e) == "ResourceNotFound"


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_iam_enforce(enforcing):
    admin = client(enforcing, "secretsmanager")
    admin.create_secret(Name="open", SecretString="1")
    admin.create_secret(Name="shut", SecretString="2")
    iam = client(enforcing, "iam")
    iam.create_user(UserName="u")
    key = iam.create_access_key(UserName="u")["AccessKey"]
    iam.put_user_policy(UserName="u", PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [
            {"Effect": "Allow", "Action": "secretsmanager:BatchGetSecretValue", "Resource": "*"},
            {"Effect": "Allow", "Action": "secretsmanager:GetSecretValue",
             "Resource": "arn:aws:secretsmanager:*:*:secret:open-*"},
            {"Effect": "Allow", "Action": "cloudwatch:PutDashboard",
             "Resource": "arn:aws:cloudwatch::000000000000:dashboard/mine"}]}))
    keys = (key["AccessKeyId"], key["SecretAccessKey"])
    sm = client(enforcing, "secretsmanager", *keys)
    assert sm.batch_get_secret_value(SecretIdList=["open"])["SecretValues"][0]["SecretString"] == "1"
    with pytest.raises(ClientError) as e:
        sm.batch_get_secret_value(SecretIdList=["open", "shut"])
    assert code(e) == "AccessDeniedException"
    cw = client(enforcing, "cloudwatch", *keys)
    cw.put_dashboard(DashboardName="mine", DashboardBody='{"widgets": []}')
    with pytest.raises(ClientError) as e:
        cw.put_dashboard(DashboardName="theirs", DashboardBody='{"widgets": []}')
    assert code(e) == "AccessDenied"
