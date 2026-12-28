# verifies(L2): aws/ecr: PutImageTagMutability, PutImageScanningConfiguration
import json

import pytest
from botocore.exceptions import ClientError

from conftest import start
from test_aws_cloudformation import client, code


def manifest(n):
    # An empty index needs no blobs uploaded first.
    return json.dumps({"schemaVersion": 2, "mediaType": "application/vnd.oci.image.index.v1+json",
                       "manifests": [], "annotations": {"n": str(n)}})


def test_settings(sandbox):
    url, sb = sandbox
    ecr = client(url, "ecr", sb["access_key"])
    ecr.create_repository(repositoryName="rr")
    ecr.put_image_scanning_configuration(repositoryName="rr", imageScanningConfiguration={"scanOnPush": True})
    ecr.put_image_tag_mutability(repositoryName="rr", imageTagMutability="IMMUTABLE")
    repo = ecr.describe_repositories(repositoryNames=["rr"])["repositories"][0]
    assert repo["imageTagMutability"] == "IMMUTABLE" and repo["imageScanningConfiguration"]["scanOnPush"]
    ecr.put_image(repositoryName="rr", imageManifest=manifest(1), imageTag="v1")
    with pytest.raises(ClientError) as e:
        ecr.put_image(repositoryName="rr", imageManifest=manifest(2), imageTag="v1")
    assert code(e) == "ImageTagAlreadyExistsException"
    ecr.put_image_tag_mutability(repositoryName="rr", imageTagMutability="MUTABLE")
    ecr.put_image(repositoryName="rr", imageManifest=manifest(2), imageTag="v1")


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_iam_enforce(enforcing):
    client(enforcing, "ecr").create_repository(repositoryName="rr")
    iam = client(enforcing, "iam")
    iam.create_user(UserName="u")
    key = iam.create_access_key(UserName="u")["AccessKey"]
    iam.put_user_policy(UserName="u", PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [
            {"Effect": "Allow", "Action": "ecr:PutImageTagMutability", "Resource": "*"}]}))
    ecr = client(enforcing, "ecr", key["AccessKeyId"], key["SecretAccessKey"])
    ecr.put_image_tag_mutability(repositoryName="rr", imageTagMutability="IMMUTABLE")
    with pytest.raises(ClientError) as e:
        ecr.put_image_scanning_configuration(repositoryName="rr", imageScanningConfiguration={"scanOnPush": True})
    assert code(e) == "AccessDeniedException"
