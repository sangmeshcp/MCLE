# verifies(L2): aws/sts: GetFederationToken
import contextlib
import json

from conftest import start
from test_aws_apigatewayv2 import client, code


def allow(action):
    return json.dumps({"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": action, "Resource": "*"}]})


def creds(c):
    return dict(aws_access_key_id=c["AccessKeyId"], aws_secret_access_key=c["SecretAccessKey"],
                aws_session_token=c.get("SessionToken"))


def test_federation_token_narrows_the_user():
    with contextlib.contextmanager(start)({"MCLE_IAM": "enforce"}) as url:
        iam = client(url, "iam")
        iam.create_user(UserName="broker")
        iam.put_user_policy(UserName="broker", PolicyName="p", PolicyDocument=allow(["s3:*", "sqs:*", "sts:GetFederationToken", "iam:*"]))
        key = iam.create_access_key(UserName="broker")["AccessKey"]
        sts = client(url, "sts", aws_access_key_id=key["AccessKeyId"], aws_secret_access_key=key["SecretAccessKey"])
        out = sts.get_federation_token(Name="bob", Policy=allow(["s3:ListAllMyBuckets", "dynamodb:ListTables", "iam:ListUsers"]))
        assert out["FederatedUser"]["Arn"].endswith(":federated-user/bob")
        fed = creds(out["Credentials"])
        assert client(url, "sts", **fed).get_caller_identity()["Arn"] == out["FederatedUser"]["Arn"]
        client(url, "s3", **fed).list_buckets()
        assert code(lambda: client(url, "sqs", **fed).list_queues()) in ("AccessDenied", "AccessDeniedException")
        assert code(lambda: client(url, "dynamodb", **fed).list_tables()) == "AccessDeniedException"
        assert code(lambda: client(url, "iam", **fed).list_users()) == "AccessDenied"
        assert code(lambda: client(url, "sts", **fed).get_federation_token(Name="again")) == "AccessDenied"
        none = creds(sts.get_federation_token(Name="nothing")["Credentials"])
        assert code(lambda: client(url, "s3", **none).list_buckets()) == "AccessDenied"
