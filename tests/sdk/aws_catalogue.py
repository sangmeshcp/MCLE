"""Shared helpers for the tests of the X-Ray, Identity Center, App Runner and analytics
services."""

import json

import boto3
import pytest
import requests
from botocore.config import Config
from botocore.exceptions import ClientError


def client(url, service, key="test", secret="test", region="us-east-1"):
    return boto3.client(service, endpoint_url=url, region_name=region, aws_access_key_id=key,
                        aws_secret_access_key=secret, config=Config(retries={"max_attempts": 1}))


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def enforce(url, services, *statements):
    """A client per service for a new user holding `statements`, with enforcement on."""
    iam = client(url, "iam")
    iam.create_user(UserName="limited")
    iam.put_user_policy(UserName="limited", PolicyName="p", PolicyDocument=json.dumps(
        {"Version": "2012-10-17", "Statement": list(statements)}))
    made = iam.create_access_key(UserName="limited")["AccessKey"]
    requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"}).raise_for_status()
    return [client(url, s, made["AccessKeyId"], made["SecretAccessKey"]) for s in services]


def denied(call, **kwargs):
    assert "AccessDenied" in code(call, **kwargs)
