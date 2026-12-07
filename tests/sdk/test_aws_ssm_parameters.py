# verifies(L2): aws/ssm: PutParameter, GetParameter, GetParameters, GetParametersByPath, DescribeParameters
# verifies(L2): aws/ssm: DeleteParameter, DeleteParameters, GetParameterHistory, LabelParameterVersion, UnlabelParameterVersion
# verifies(L2): aws/ssm: ListTagsForResource, AddTagsToResource, RemoveTagsFromResource
import base64

import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def clients(sandbox):
    url, sb = sandbox
    kw = dict(endpoint_url=url, region_name="us-east-1",
              aws_access_key_id=sb["access_key"], aws_secret_access_key="x")
    return boto3.client("ssm", **kw), boto3.client("kms", **kw), boto3.client("secretsmanager", **kw)


def code(fn, **kw):
    with pytest.raises(ClientError) as e:
        fn(**kw)
    return e.value.response["Error"]["Code"]


def test_versions_selectors_and_labels(clients):
    ssm, _, _ = clients
    put = ssm.put_parameter(Name="/app/url", Value="v1", Type="String")
    assert (put["Version"], put["Tier"]) == (1, "Standard")
    assert code(ssm.put_parameter, Name="/app/url", Value="v2", Type="String") == "ParameterAlreadyExists"
    assert ssm.put_parameter(Name="/app/url", Value="v2", Overwrite=True)["Version"] == 2
    assert code(ssm.put_parameter, Name="/app/url", Value="v3", Overwrite=True,
                Tags=[{"Key": "a", "Value": "b"}]) == "ValidationException"

    p = ssm.get_parameter(Name="/app/url")["Parameter"]
    assert (p["Value"], p["Version"], p["Type"]) == ("v2", 2, "String")
    assert p["ARN"].endswith(":parameter/app/url")
    assert ssm.get_parameter(Name="/app/url:1")["Parameter"]["Value"] == "v1"
    assert code(ssm.get_parameter, Name="/app/url:9") == "ParameterVersionNotFound"

    labeled = ssm.label_parameter_version(Name="/app/url", ParameterVersion=1, Labels=["prod", "1bad"])
    assert labeled["InvalidLabels"] == ["1bad"]
    assert ssm.get_parameter(Name="/app/url:prod")["Parameter"]["Selector"] == ":prod"
    ssm.label_parameter_version(Name="/app/url", Labels=["prod"])
    assert ssm.get_parameter(Name="/app/url:prod")["Parameter"]["Value"] == "v2"
    hist = ssm.get_parameter_history(Name="/app/url")["Parameters"]
    assert [(h["Version"], h["Labels"]) for h in hist] == [(1, []), (2, ["prod"])]
    un = ssm.unlabel_parameter_version(Name="/app/url", ParameterVersion=2, Labels=["prod", "nope"])
    assert (un["RemovedLabels"], un["InvalidLabels"]) == (["prod"], ["nope"])

    assert code(ssm.put_parameter, Name="/aws/x", Value="v", Type="String") == "ValidationException"
    assert code(ssm.get_parameter, Name="/missing") == "ParameterNotFound"


def test_paths_filters_and_bulk(clients):
    ssm, _, _ = clients
    for name in ["/svc/a", "/svc/b", "/svc/deep/c", "/other/d"]:
        ssm.put_parameter(Name=name, Value=name, Type="String", Tags=[{"Key": "team", "Value": name.split("/")[1]}])
    names = lambda r: sorted(p["Name"] for p in r["Parameters"])
    assert names(ssm.get_parameters_by_path(Path="/svc")) == ["/svc/a", "/svc/b"]
    assert names(ssm.get_parameters_by_path(Path="/svc", Recursive=True)) == ["/svc/a", "/svc/b", "/svc/deep/c"]
    first = ssm.get_parameters_by_path(Path="/svc", Recursive=True, MaxResults=2)
    assert len(first["Parameters"]) == 2 and "NextToken" in first
    rest = ssm.get_parameters_by_path(Path="/svc", Recursive=True, MaxResults=2, NextToken=first["NextToken"])
    assert len(rest["Parameters"]) == 1
    paginator = ssm.get_paginator("get_parameters_by_path")
    assert sum(len(p["Parameters"]) for p in paginator.paginate(Path="/", Recursive=True)) == 4

    d = ssm.describe_parameters(ParameterFilters=[{"Key": "Path", "Option": "Recursive", "Values": ["/svc"]}])
    assert names(d) == ["/svc/a", "/svc/b", "/svc/deep/c"]
    d = ssm.describe_parameters(ParameterFilters=[{"Key": "tag:team", "Values": ["other"]}])
    assert names(d) == ["/other/d"]
    d = ssm.describe_parameters(ParameterFilters=[{"Key": "Name", "Option": "BeginsWith", "Values": ["/svc/d"]}])
    assert names(d) == ["/svc/deep/c"]

    got = ssm.get_parameters(Names=["/svc/a", "/nope", "/svc/b:1"])
    assert names(got) == ["/svc/a", "/svc/b"] and got["InvalidParameters"] == ["/nope"]

    ssm.add_tags_to_resource(ResourceType="Parameter", ResourceId="/svc/a", Tags=[{"Key": "env", "Value": "dev"}])
    ssm.remove_tags_from_resource(ResourceType="Parameter", ResourceId="/svc/a", TagKeys=["team"])
    assert ssm.list_tags_for_resource(ResourceType="Parameter", ResourceId="/svc/a")["TagList"] == [{"Key": "env", "Value": "dev"}]

    deleted = ssm.delete_parameters(Names=["/svc/a", "/nope"])
    assert (deleted["DeletedParameters"], deleted["InvalidParameters"]) == (["/svc/a"], ["/nope"])
    ssm.delete_parameter(Name="/svc/b")
    assert code(ssm.delete_parameter, Name="/svc/b") == "ParameterNotFound"


def test_secure_string_and_secret_reference(clients):
    ssm, kms, sm = clients
    ssm.put_parameter(Name="/db/pass", Value="hunter2", Type="SecureString")
    enc = ssm.get_parameter(Name="/db/pass")["Parameter"]["Value"]
    assert enc != "hunter2" and base64.b64decode(enc)
    assert ssm.get_parameter(Name="/db/pass", WithDecryption=True)["Parameter"]["Value"] == "hunter2"
    meta = ssm.describe_parameters(ParameterFilters=[{"Key": "Name", "Values": ["/db/pass"]}])["Parameters"][0]
    assert meta["KeyId"] == "alias/aws/ssm"

    key = kms.create_key()["KeyMetadata"]["KeyId"]
    ssm.put_parameter(Name="/db/own", Value="s3cret", Type="SecureString", KeyId=key)
    assert ssm.get_parameter(Name="/db/own", WithDecryption=True)["Parameter"]["Value"] == "s3cret"
    assert code(ssm.put_parameter, Name="/db/bad", Value="x", Type="SecureString", KeyId="nope") == "InvalidKeyId"

    sm.create_secret(Name="api", SecretString="tok")
    ref = ssm.get_parameter(Name="/aws/reference/secretsmanager/api", WithDecryption=True)["Parameter"]
    assert ref["Value"] == "tok"
    assert code(ssm.get_parameter, Name="/aws/reference/secretsmanager/api") == "ValidationException"


def test_history_limit(clients):
    ssm, _, _ = clients
    ssm.put_parameter(Name="lim", Value="0", Type="String")
    ssm.label_parameter_version(Name="lim", ParameterVersion=1, Labels=["keep"])
    for i in range(1, 100):
        ssm.put_parameter(Name="lim", Value=str(i), Overwrite=True)
    assert code(ssm.put_parameter, Name="lim", Value="x", Overwrite=True) == "ParameterMaxVersionLimitExceeded"
    ssm.unlabel_parameter_version(Name="lim", ParameterVersion=1, Labels=["keep"])
    assert ssm.put_parameter(Name="lim", Value="x", Overwrite=True)["Version"] == 101
    hist = list(ssm.get_paginator("get_parameter_history").paginate(Name="lim"))
    assert sum(len(p["Parameters"]) for p in hist) == 100
