# verifies(L2): aws/lambda: PutProvisionedConcurrencyConfig, GetProvisionedConcurrencyConfig, ListProvisionedConcurrencyConfigs, DeleteProvisionedConcurrencyConfig
# verifies(L2): aws/lambda: CreateCodeSigningConfig, GetCodeSigningConfig, UpdateCodeSigningConfig, DeleteCodeSigningConfig, ListCodeSigningConfigs, ListFunctionsByCodeSigningConfig
# verifies(L2): aws/lambda: PutFunctionCodeSigningConfig, GetFunctionCodeSigningConfig, DeleteFunctionCodeSigningConfig
# verifies(L2): aws/lambda: AddLayerVersionPermission, GetLayerVersionPolicy, RemoveLayerVersionPermission
# verifies(L2): aws/lambda: PutResourcePolicy, GetResourcePolicy, DeleteResourcePolicy
import io
import json
import zipfile

import boto3
import pytest
from botocore.exceptions import ClientError
from conftest import start


def code(call):
    with pytest.raises(ClientError) as e:
        call()
    return e.value.response["Error"]["Code"]


def package():
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w") as z:
        z.writestr("index.py", "def handler(event, context):\n    return 'ok'\n")
    return out.getvalue()


def kwargs(url, key="x", secret="x"):
    return dict(endpoint_url=url, region_name="us-east-1", aws_access_key_id=key, aws_secret_access_key=secret)


def function(client, name, **extra):
    return client.create_function(FunctionName=name, Runtime="python3.12", Handler="index.handler",
                                  Role="arn:aws:iam::000000000000:role/r", Code={"ZipFile": package()}, **extra)


def test_provisioned_concurrency(sandbox):
    url, sb = sandbox
    lam = boto3.client("lambda", **kwargs(url, sb["access_key"]))
    function(lam, "warm")
    version = lam.publish_version(FunctionName="warm")["Version"]
    lam.create_alias(FunctionName="warm", Name="live", FunctionVersion=version)
    put = lambda q, n: lam.put_provisioned_concurrency_config(FunctionName="warm", Qualifier=q, ProvisionedConcurrentExecutions=n)
    assert code(lambda: lam.get_provisioned_concurrency_config(FunctionName="warm", Qualifier="live")) == "ProvisionedConcurrencyConfigNotFoundException"
    assert code(lambda: put("$LATEST", 1)) == "InvalidParameterValueException"
    assert put("live", 5)["Status"] == "READY"
    assert code(lambda: put(version, 1)) == "ResourceConflictException"
    got = lam.get_provisioned_concurrency_config(FunctionName="warm", Qualifier="live")
    assert got["AvailableProvisionedConcurrentExecutions"] == 5
    listed = lam.list_provisioned_concurrency_configs(FunctionName="warm")["ProvisionedConcurrencyConfigs"]
    assert [c["FunctionArn"].split(":")[-1] for c in listed] == ["live"]
    assert code(lambda: lam.put_function_concurrency(FunctionName="warm", ReservedConcurrentExecutions=4)) == "InvalidParameterValueException"
    lam.delete_provisioned_concurrency_config(FunctionName="warm", Qualifier="live")
    assert lam.list_provisioned_concurrency_configs(FunctionName="warm")["ProvisionedConcurrencyConfigs"] == []


def test_code_signing(sandbox):
    url, sb = sandbox
    lam = boto3.client("lambda", **kwargs(url, sb["access_key"]))
    publishers = {"SigningProfileVersionArns": ["arn:aws:signer:us-east-1:000000000000:/signing-profiles/p/1"]}
    made = lam.create_code_signing_config(AllowedPublishers=publishers, Tags={"a": "1"})["CodeSigningConfig"]
    arn = made["CodeSigningConfigArn"]
    assert made["CodeSigningPolicies"]["UntrustedArtifactOnDeployment"] == "Warn"
    assert lam.get_code_signing_config(CodeSigningConfigArn=arn)["CodeSigningConfig"]["CodeSigningConfigId"] == made["CodeSigningConfigId"]
    assert [c["CodeSigningConfigArn"] for c in lam.list_code_signing_configs()["CodeSigningConfigs"]] == [arn]
    assert lam.list_tags(Resource=arn)["Tags"] == {"a": "1"}
    lam.tag_resource(Resource=arn, Tags={"b": "2"})
    lam.untag_resource(Resource=arn, TagKeys=["a"])
    assert lam.list_tags(Resource=arn)["Tags"] == {"b": "2"}

    function(lam, "signed", CodeSigningConfigArn=arn)
    assert lam.get_function_code_signing_config(FunctionName="signed")["CodeSigningConfigArn"] == arn
    assert lam.list_functions_by_code_signing_config(CodeSigningConfigArn=arn)["FunctionArns"][0].endswith(":signed")
    assert code(lambda: lam.delete_code_signing_config(CodeSigningConfigArn=arn)) == "ResourceConflictException"
    lam.update_code_signing_config(CodeSigningConfigArn=arn, CodeSigningPolicies={"UntrustedArtifactOnDeployment": "Enforce"})
    assert code(lambda: lam.update_function_code(FunctionName="signed", ZipFile=package())) == "CodeVerificationFailedException"
    assert code(lambda: function(lam, "refused", CodeSigningConfigArn=arn)) == "CodeVerificationFailedException"
    lam.delete_function_code_signing_config(FunctionName="signed")
    lam.update_function_code(FunctionName="signed", ZipFile=package())
    assert code(lambda: lam.put_function_code_signing_config(FunctionName="signed", CodeSigningConfigArn=arn[:-1] + "0")) == "CodeSigningConfigNotFoundException"
    lam.put_function_code_signing_config(FunctionName="signed", CodeSigningConfigArn=arn)
    lam.delete_function(FunctionName="signed")
    lam.delete_code_signing_config(CodeSigningConfigArn=arn)
    assert code(lambda: lam.get_code_signing_config(CodeSigningConfigArn=arn)) == "ResourceNotFoundException"


def test_layer_permissions(sandbox):
    url, sb = sandbox
    lam = boto3.client("lambda", **kwargs(url, sb["access_key"]))
    version = lam.publish_layer_version(LayerName="lib", Content={"ZipFile": package()})["Version"]
    at = dict(LayerName="lib", VersionNumber=version)
    assert code(lambda: lam.get_layer_version_policy(**at)) == "ResourceNotFoundException"
    grant = dict(StatementId="s1", Action="lambda:GetLayerVersion", Principal="123456789012")
    made = lam.add_layer_version_permission(**at, **grant)
    assert json.loads(made["Statement"])["Principal"] == {"AWS": "arn:aws:iam::123456789012:root"}
    assert code(lambda: lam.add_layer_version_permission(**at, **grant)) == "ResourceConflictException"
    got = lam.get_layer_version_policy(**at)
    assert got["RevisionId"] == made["RevisionId"]
    assert code(lambda: lam.remove_layer_version_permission(**at, StatementId="s1", RevisionId="0" * 36)) == "PreconditionFailedException"
    lam.remove_layer_version_permission(**at, StatementId="s1")
    assert code(lambda: lam.get_layer_version_policy(**at)) == "ResourceNotFoundException"


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_resource_policy(enforcing):
    lam = boto3.client("lambda", **kwargs(enforcing, "test"))
    if not hasattr(lam, "put_resource_policy"):
        pytest.skip("this boto3 has no put_resource_policy")
    iam = boto3.client("iam", **kwargs(enforcing, "test"))
    arn = function(lam, "policied")["FunctionArn"]
    iam.create_user(UserName="caller")
    key = iam.create_access_key(UserName="caller")["AccessKey"]
    caller = boto3.client("lambda", **kwargs(enforcing, key["AccessKeyId"], key["SecretAccessKey"]))
    assert code(lambda: caller.get_function(FunctionName="policied")) == "AccessDeniedException"

    allow = {"Sid": "read", "Effect": "Allow", "Principal": {"AWS": f"arn:aws:iam::000000000000:user/caller"},
             "Action": "lambda:GetFunction", "Resource": arn}
    policy = json.dumps({"Version": "2012-10-17", "Statement": [allow]})
    made = lam.put_resource_policy(ResourceArn=arn, Policy=policy)
    assert json.loads(lam.get_resource_policy(ResourceArn=arn)["Policy"])["Statement"] == [allow]
    assert json.loads(lam.get_policy(FunctionName="policied")["Policy"])["Statement"] == [allow]
    assert caller.get_function(FunctionName="policied")["Configuration"]["FunctionName"] == "policied"
    assert code(lambda: lam.put_resource_policy(ResourceArn=arn, Policy=policy, RevisionId="0" * 36)) == "PreconditionFailedException"
    public = json.dumps({"Version": "2012-10-17", "Statement": [{**allow, "Principal": "*"}]})
    assert code(lambda: lam.put_resource_policy(ResourceArn=arn, Policy=public)) == "PublicPolicyException"
    lam.delete_resource_policy(ResourceArn=arn, RevisionId=made["RevisionId"])
    assert code(lambda: lam.get_resource_policy(ResourceArn=arn)) == "ResourceNotFoundException"
    assert code(lambda: caller.get_function(FunctionName="policied")) == "AccessDeniedException"
