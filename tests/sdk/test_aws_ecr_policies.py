# verifies(L2): aws/ecr: PutLifecyclePolicy, GetLifecyclePolicy, DeleteLifecyclePolicy
# verifies(L2): aws/ecr: SetRepositoryPolicy, GetRepositoryPolicy, DeleteRepositoryPolicy
# verifies(L2): aws/ecr: TagResource, ListTagsForResource
import json

import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def ecr(sandbox):
    url, sb = sandbox
    return boto3.client("ecr", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(fn, **kw):
    with pytest.raises(ClientError) as e:
        fn(**kw)
    return e.value.response["Error"]["Code"]


LIFECYCLE = json.dumps({"rules": [{"rulePriority": 1, "description": "expire",
                                   "selection": {"tagStatus": "untagged", "countType": "imageCountMoreThan", "countNumber": 5},
                                   "action": {"type": "expire"}}]})
POLICY = json.dumps({"Version": "2012-10-17", "Statement": [{
    "Sid": "pull", "Effect": "Allow", "Principal": {"AWS": "arn:aws:iam::123456789012:root"},
    "Action": ["ecr:GetDownloadUrlForLayer", "ecr:BatchGetImage"]}]})


def test_lifecycle_policy(ecr):
    ecr.create_repository(repositoryName="app")
    assert code(ecr.get_lifecycle_policy, repositoryName="app") == "LifecyclePolicyNotFoundException"
    assert code(ecr.put_lifecycle_policy, repositoryName="nope", lifecyclePolicyText=LIFECYCLE) == "RepositoryNotFoundException"

    put = ecr.put_lifecycle_policy(repositoryName="app", lifecyclePolicyText=LIFECYCLE)
    assert put["repositoryName"] == "app" and put["lifecyclePolicyText"] == LIFECYCLE
    got = ecr.get_lifecycle_policy(repositoryName="app")
    assert got["lifecyclePolicyText"] == LIFECYCLE and got["repositoryName"] == "app"

    newer = json.dumps({"rules": [{"rulePriority": 2, "description": "age", "selection": {
        "tagStatus": "any", "countType": "sinceImagePushed", "countUnit": "days", "countNumber": 30},
        "action": {"type": "expire"}}]})
    ecr.put_lifecycle_policy(repositoryName="app", lifecyclePolicyText=newer)
    assert ecr.get_lifecycle_policy(repositoryName="app")["lifecyclePolicyText"] == newer

    gone = ecr.delete_lifecycle_policy(repositoryName="app")
    assert gone["lifecyclePolicyText"] == newer
    assert code(ecr.get_lifecycle_policy, repositoryName="app") == "LifecyclePolicyNotFoundException"
    assert code(ecr.delete_lifecycle_policy, repositoryName="app") == "LifecyclePolicyNotFoundException"
    assert code(ecr.delete_lifecycle_policy, repositoryName="nope") == "RepositoryNotFoundException"


def test_repository_policy(ecr):
    ecr.create_repository(repositoryName="app")
    assert code(ecr.get_repository_policy, repositoryName="app") == "RepositoryPolicyNotFoundException"
    assert code(ecr.set_repository_policy, repositoryName="nope", policyText=POLICY) == "RepositoryNotFoundException"

    out = ecr.set_repository_policy(repositoryName="app", policyText=POLICY)
    assert out["repositoryName"] == "app" and json.loads(out["policyText"]) == json.loads(POLICY)
    assert json.loads(ecr.get_repository_policy(repositoryName="app")["policyText"]) == json.loads(POLICY)

    other = json.dumps({"Version": "2012-10-17", "Statement": [{
        "Sid": "all", "Effect": "Allow", "Principal": "*", "Action": ["ecr:BatchGetImage"]}]})
    ecr.set_repository_policy(repositoryName="app", policyText=other)
    assert json.loads(ecr.get_repository_policy(repositoryName="app")["policyText"])["Statement"][0]["Sid"] == "all"

    gone = ecr.delete_repository_policy(repositoryName="app")
    assert json.loads(gone["policyText"])["Statement"][0]["Sid"] == "all"
    assert code(ecr.get_repository_policy, repositoryName="app") == "RepositoryPolicyNotFoundException"
    assert code(ecr.delete_repository_policy, repositoryName="app") == "RepositoryPolicyNotFoundException"


def test_tags(ecr):
    arn = ecr.create_repository(repositoryName="app", tags=[{"Key": "env", "Value": "dev"}])["repository"]["repositoryArn"]
    assert ecr.list_tags_for_resource(resourceArn=arn)["tags"] == [{"Key": "env", "Value": "dev"}]
    ecr.tag_resource(resourceArn=arn, tags=[{"Key": "env", "Value": "prod"}, {"Key": "team", "Value": "a"}])
    tags = {t["Key"]: t["Value"] for t in ecr.list_tags_for_resource(resourceArn=arn)["tags"]}
    assert tags == {"env": "prod", "team": "a"}
    ecr.tag_resource(resourceArn=arn, tags=[{"Key": "team", "Value": "b"}])
    tags = {t["Key"]: t["Value"] for t in ecr.list_tags_for_resource(resourceArn=arn)["tags"]}
    assert tags == {"env": "prod", "team": "b"}
    missing = arn.replace("repository/app", "repository/nope")
    assert code(ecr.list_tags_for_resource, resourceArn=missing) == "RepositoryNotFoundException"
    assert code(ecr.tag_resource, resourceArn=missing, tags=[{"Key": "a", "Value": "b"}]) == "RepositoryNotFoundException"
