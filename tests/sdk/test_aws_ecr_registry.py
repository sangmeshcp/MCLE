# verifies(L2): aws/ecr: PutRegistryPolicy, GetRegistryPolicy, DeleteRegistryPolicy, DescribeRegistry, PutRegistryScanningConfiguration, GetRegistryScanningConfiguration, BatchGetRepositoryScanningConfiguration, StartLifecyclePolicyPreview, GetLifecyclePolicyPreview, UntagResource
# verifies(L1): aws/ecr: PutReplicationConfiguration, StartImageScan, DescribeImageScanFindings
import hashlib
import json

import pytest
from botocore.exceptions import ClientError

from test_aws_cloudformation import client, code


def failing(call, expected, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    assert code(e) == expected, (code(e), str(e.value))


def push(ecr, repo, tag, body):
    data = json.dumps(body).encode()
    digest = "sha256:" + hashlib.sha256(data).hexdigest()
    upload = ecr.initiate_layer_upload(repositoryName=repo)["uploadId"]
    ecr.upload_layer_part(repositoryName=repo, uploadId=upload, partFirstByte=0, partLastByte=len(data) - 1,
                          layerPartBlob=data)
    ecr.complete_layer_upload(repositoryName=repo, uploadId=upload, layerDigests=[digest])
    manifest = json.dumps({
        "schemaVersion": 2, "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {"mediaType": "application/vnd.oci.image.config.v1+json", "digest": digest, "size": len(data)},
        "layers": [],
    })
    args = {"imageTag": tag} if tag else {}
    return ecr.put_image(repositoryName=repo, imageManifest=manifest, **args)["image"]["imageId"]["imageDigest"]


def test_registry_settings(sandbox):
    url, sb = sandbox
    ecr = client(url, "ecr", sb["access_key"])
    failing(ecr.get_registry_policy, "RegistryPolicyNotFoundException")
    policy = json.dumps({"Version": "2012-10-17", "Statement": []})
    ecr.put_registry_policy(policyText=policy)
    assert ecr.get_registry_policy()["policyText"] == policy
    ecr.delete_registry_policy()
    failing(ecr.delete_registry_policy, "RegistryPolicyNotFoundException")
    assert ecr.describe_registry()["replicationConfiguration"]["rules"] == []
    ecr.put_replication_configuration(replicationConfiguration={"rules": []})
    failing(ecr.put_replication_configuration, "ValidationException", replicationConfiguration={
        "rules": [{"destinations": [{"region": "us-west-2", "registryId": "000000000000"}]}]})

    arn = ecr.create_repository(repositoryName="app/web", tags=[{"Key": "a", "Value": "1"},
                                                              {"Key": "b", "Value": "2"}])["repository"][
        "repositoryArn"]
    ecr.untag_resource(resourceArn=arn, tagKeys=["a"])
    assert ecr.list_tags_for_resource(resourceArn=arn)["tags"] == [{"Key": "b", "Value": "2"}]
    assert ecr.get_registry_scanning_configuration()["scanningConfiguration"]["scanType"] == "BASIC"
    ecr.put_registry_scanning_configuration(scanType="BASIC", rules=[
        {"scanFrequency": "SCAN_ON_PUSH", "repositoryFilters": [{"filter": "app/*", "filterType": "WILDCARD"}]}])
    got = ecr.batch_get_repository_scanning_configuration(repositoryNames=["app/web", "nope"])
    assert got["scanningConfigurations"][0]["scanFrequency"] == "SCAN_ON_PUSH"
    assert got["failures"][0]["failureCode"] == "REPOSITORY_NOT_FOUND"


def test_preview_and_scan(sandbox):
    url, sb = sandbox
    ecr = client(url, "ecr", sb["access_key"])
    ecr.create_repository(repositoryName="lc")
    first = push(ecr, "lc", "v1", {"n": 1})
    push(ecr, "lc", "v2", {"n": 2})
    bare = push(ecr, "lc", None, {"n": 3})
    failing(ecr.get_lifecycle_policy_preview, "LifecyclePolicyPreviewNotFoundException", repositoryName="lc")
    failing(ecr.start_lifecycle_policy_preview, "LifecyclePolicyNotFoundException", repositoryName="lc")
    rules = {"rules": [
        {"rulePriority": 1, "action": {"type": "expire"}, "selection": {
            "tagStatus": "tagged", "tagPrefixList": ["v"], "countType": "imageCountMoreThan", "countNumber": 1}},
        {"rulePriority": 2, "action": {"type": "expire"}, "selection": {
            "tagStatus": "untagged", "countType": "sinceImagePushed", "countUnit": "days", "countNumber": 14}}]}
    ecr.start_lifecycle_policy_preview(repositoryName="lc", lifecyclePolicyText=json.dumps(rules))
    preview = ecr.get_lifecycle_policy_preview(repositoryName="lc")
    assert preview["status"] == "COMPLETE" and preview["summary"]["expiringImageTotalCount"] == 1
    assert [r["imageDigest"] for r in preview["previewResults"]] == [first] and bare != first

    failing(ecr.describe_image_scan_findings, "ScanNotFoundException", repositoryName="lc", imageId={"imageTag": "v1"})
    assert ecr.start_image_scan(repositoryName="lc", imageId={"imageTag": "v1"})["imageScanStatus"]["status"] == "FAILED"
    found = ecr.describe_image_scan_findings(repositoryName="lc", imageId={"imageTag": "v1"})
    assert found["imageScanStatus"]["status"] == "FAILED"
