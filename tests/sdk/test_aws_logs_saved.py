# verifies(L2): aws/logs: PutResourcePolicy, DescribeResourcePolicies, DeleteResourcePolicy
# verifies(L2): aws/logs: PutQueryDefinition, DescribeQueryDefinitions, DeleteQueryDefinition
import json

import pytest
from botocore.exceptions import ClientError

from conftest import start
from test_aws_cloudformation import client, code


def test_resource_policies_and_query_definitions(sandbox):
    url, sb = sandbox
    logs = client(url, "logs", sb["access_key"])
    doc = json.dumps({"Version": "2012-10-17", "Statement": [
        {"Effect": "Allow", "Principal": {"Service": "es.amazonaws.com"}, "Action": "logs:PutLogEvents",
         "Resource": "*"}]})
    assert logs.put_resource_policy(policyName="p", policyDocument=doc)["resourcePolicy"]["policyName"] == "p"
    assert logs.describe_resource_policies()["resourcePolicies"][0]["policyDocument"] == doc
    logs.delete_resource_policy(policyName="p")
    with pytest.raises(ClientError) as e:
        logs.delete_resource_policy(policyName="p")
    assert code(e) == "ResourceNotFoundException"

    made = logs.put_query_definition(name="errors", queryString="filter @message like /ERROR/")["queryDefinitionId"]
    logs.put_query_definition(queryDefinitionId=made, name="errors", queryString="limit 5",
                              logGroupNames=["g"])
    found = logs.describe_query_definitions(queryDefinitionNamePrefix="err")["queryDefinitions"]
    assert [(q["queryDefinitionId"], q["queryString"], q["logGroupNames"]) for q in found] == [(made, "limit 5", ["g"])]
    assert logs.delete_query_definition(queryDefinitionId=made)["success"]


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_iam_enforce(enforcing):
    iam = client(enforcing, "iam")
    iam.create_user(UserName="u")
    key = iam.create_access_key(UserName="u")["AccessKey"]
    iam.put_user_policy(UserName="u", PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [
            {"Effect": "Allow", "Action": "logs:DescribeQueryDefinitions", "Resource": "*"}]}))
    logs = client(enforcing, "logs", key["AccessKeyId"], key["SecretAccessKey"])
    assert logs.describe_query_definitions()["queryDefinitions"] == []
    with pytest.raises(ClientError) as e:
        logs.put_query_definition(name="n", queryString="limit 1")
    assert code(e) == "AccessDeniedException"
