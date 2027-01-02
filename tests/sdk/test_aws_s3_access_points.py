# verifies(L2): aws/s3control: CreateAccessPoint, GetAccessPoint, ListAccessPoints, DeleteAccessPoint
# verifies(L2): aws/s3control: PutAccessPointPolicy, GetAccessPointPolicy, DeleteAccessPointPolicy, GetAccessPointPolicyStatus
# verifies(L2): aws/s3control: CreateMultiRegionAccessPoint, GetMultiRegionAccessPoint, ListMultiRegionAccessPoints, DeleteMultiRegionAccessPoint
# verifies(L2): aws/s3control: DescribeMultiRegionAccessPointOperation, PutMultiRegionAccessPointPolicy, GetMultiRegionAccessPointPolicy, GetMultiRegionAccessPointPolicyStatus
# verifies(L2): aws/s3control: PutStorageLensConfiguration, GetStorageLensConfiguration, ListStorageLensConfigurations, DeleteStorageLensConfiguration
# verifies(L2): aws/s3control: PutStorageLensConfigurationTagging, GetStorageLensConfigurationTagging, DeleteStorageLensConfigurationTagging
import json

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError
from conftest import start


def code(call):
    with pytest.raises(ClientError) as e:
        call()
    return e.value.response["Error"]["Code"]


def setup(sandbox):
    url, sb = sandbox
    kw = dict(endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"], aws_secret_access_key="x")
    account = boto3.client("sts", **kw).get_caller_identity()["Account"]
    ctl = boto3.client("s3control", **kw)

    # The endpoint rules prefix the host with the account ID; the emulator is at plain localhost.
    def unprefix(request, **_):
        request.url = request.url.replace(f"//{account}.", "//", 1)

    ctl.meta.events.register("before-send.s3-control", unprefix)
    s3 = boto3.client("s3", config=Config(s3={"addressing_style": "path"}), **kw)
    return s3, ctl, account, kw


def test_access_point(sandbox):
    s3, ctl, account, kw = setup(sandbox)
    s3.create_bucket(Bucket="behind")
    made = ctl.create_access_point(AccountId=account, Name="front", Bucket="behind")
    arn, alias = made["AccessPointArn"], made["Alias"]
    assert arn.endswith(":accesspoint/front") and alias.endswith("-s3alias")
    got = ctl.get_access_point(AccountId=account, Name="front")
    assert got["Bucket"] == "behind" and got["NetworkOrigin"] == "Internet"
    assert got["PublicAccessBlockConfiguration"]["BlockPublicPolicy"]
    assert [p["Name"] for p in ctl.list_access_points(AccountId=account, Bucket="behind")["AccessPointList"]] == ["front"]
    assert code(lambda: ctl.create_access_point(AccountId=account, Name="front", Bucket="behind")) == "AccessPointAlreadyOwnedByYou"
    assert code(lambda: ctl.create_access_point(AccountId=account, Name="other", Bucket="absent")) == "NoSuchBucket"
    assert code(lambda: s3.delete_bucket(Bucket="behind")) == "InvalidRequest"

    s3.put_object(Bucket=alias, Key="a/b", Body=b"via")
    assert s3.get_object(Bucket="behind", Key="a/b")["Body"].read() == b"via"
    assert [o["Key"] for o in s3.list_objects_v2(Bucket=alias)["Contents"]] == ["a/b"]
    s3.copy_object(Bucket="behind", Key="copy", CopySource={"Bucket": alias, "Key": "a/b"})
    assert code(lambda: s3.put_bucket_versioning(Bucket=alias, VersioningConfiguration={"Status": "Enabled"})) == "MethodNotAllowed"

    # The ARN form: the SDK puts the access point in the host name.
    by_arn = boto3.client("s3", **kw)

    def to_path(request, **_):
        label = f"front-{account}"
        request.url = request.url.replace(f"//{label}.", "//", 1).replace("/a/b", f"/{label}/a/b")

    by_arn.meta.events.register("before-send.s3", to_path)
    assert by_arn.get_object(Bucket=arn, Key="a/b")["Body"].read() == b"via"

    deny = {"Version": "2012-10-17", "Statement": [{"Effect": "Deny", "Principal": "*", "Action": "s3:GetObject", "Resource": f"{arn}/object/*"}]}
    assert code(lambda: ctl.get_access_point_policy(AccountId=account, Name="front")) == "NoSuchAccessPointPolicy"
    ctl.put_access_point_policy(AccountId=account, Name="front", Policy=json.dumps(deny))
    assert json.loads(ctl.get_access_point_policy(AccountId=account, Name="front")["Policy"]) == deny
    assert not ctl.get_access_point_policy_status(AccountId=account, Name="front")["PolicyStatus"]["IsPublic"]
    public = {"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Principal": "*", "Action": "s3:GetObject", "Resource": f"{arn}/object/*"}]}
    assert code(lambda: ctl.put_access_point_policy(AccountId=account, Name="front", Policy=json.dumps(public))) == "AccessDenied"
    ctl.delete_access_point_policy(AccountId=account, Name="front")

    ctl.tag_resource(AccountId=account, ResourceArn=arn, Tags=[{"Key": "k", "Value": "v"}])
    assert ctl.list_tags_for_resource(AccountId=account, ResourceArn=arn)["Tags"] == [{"Key": "k", "Value": "v"}]
    ctl.untag_resource(AccountId=account, ResourceArn=arn, TagKeys=["k"])
    assert ctl.list_tags_for_resource(AccountId=account, ResourceArn=arn)["Tags"] == []

    ctl.create_access_point(AccountId=account, Name="inside", Bucket="behind", VpcConfiguration={"VpcId": "vpc-1"})
    assert code(lambda: s3.list_objects_v2(Bucket=f"inside-{account}")) == "AccessDenied"
    ctl.delete_access_point(AccountId=account, Name="inside")
    ctl.delete_access_point(AccountId=account, Name="front")
    assert code(lambda: ctl.get_access_point(AccountId=account, Name="front")) == "NoSuchAccessPoint"


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_access_point_policy_and_arn_are_what_iam_judges(enforcing):
    kw = dict(endpoint_url=enforcing, region_name="us-east-1", aws_access_key_id="test", aws_secret_access_key="x")
    path = Config(s3={"addressing_style": "path"})
    s3, iam, ctl = boto3.client("s3", config=path, **kw), boto3.client("iam", **kw), boto3.client("s3control", **kw)
    account = boto3.client("sts", **kw).get_caller_identity()["Account"]

    def unprefix(request, **_):
        request.url = request.url.replace(f"//{account}.", "//", 1)

    ctl.meta.events.register("before-send.s3-control", unprefix)
    s3.create_bucket(Bucket="guarded")
    s3.put_object(Bucket="guarded", Key="a", Body=b"via")
    made = ctl.create_access_point(AccountId=account, Name="door", Bucket="guarded")
    arn, alias = made["AccessPointArn"], made["Alias"]
    iam.create_user(UserName="reader")
    iam.put_user_policy(UserName="reader", PolicyName="p", PolicyDocument=json.dumps({"Version": "2012-10-17", "Statement": [
        {"Effect": "Allow", "Action": "s3:*", "Resource": [arn, f"{arn}/object/*"]}]}))
    key = iam.create_access_key(UserName="reader")["AccessKey"]
    reader = boto3.client("s3", config=path, endpoint_url=enforcing, region_name="us-east-1",
                          aws_access_key_id=key["AccessKeyId"], aws_secret_access_key=key["SecretAccessKey"])
    assert reader.get_object(Bucket=alias, Key="a")["Body"].read() == b"via"
    assert code(lambda: reader.get_object(Bucket="guarded", Key="a")) == "AccessDenied"
    deny = {"Version": "2012-10-17", "Statement": [{"Effect": "Deny", "Principal": "*", "Action": "s3:GetObject",
                                                    "Resource": f"{arn}/object/*"}]}
    ctl.put_access_point_policy(AccountId=account, Name="door", Policy=json.dumps(deny))
    assert code(lambda: reader.get_object(Bucket=alias, Key="a")) == "AccessDenied"


def test_multi_region_access_point(sandbox):
    s3, ctl, account, _ = setup(sandbox)
    s3.create_bucket(Bucket="one-region")
    made = ctl.create_multi_region_access_point(AccountId=account, Details={"Name": "global", "Regions": [{"Bucket": "one-region"}]})
    token = made["RequestTokenARN"]
    op = ctl.describe_multi_region_access_point_operation(AccountId=account, RequestTokenARN=token)["AsyncOperation"]
    assert op["RequestStatus"] == "SUCCEEDED"
    got = ctl.get_multi_region_access_point(AccountId=account, Name="global")["AccessPoint"]
    assert got["Status"] == "READY" and got["Regions"] == [{"Bucket": "one-region", "Region": "us-east-1", "BucketAccountId": account}]
    assert [p["Name"] for p in ctl.list_multi_region_access_points(AccountId=account)["AccessPoints"]] == ["global"]
    s3.put_object(Bucket=got["Alias"], Key="k", Body=b"global")
    assert s3.get_object(Bucket="one-region", Key="k")["Body"].read() == b"global"

    policy = {"Version": "2012-10-17", "Statement": [{"Effect": "Deny", "Principal": "*", "Action": "s3:DeleteObject", "Resource": "*"}]}
    ctl.put_multi_region_access_point_policy(AccountId=account, Details={"Name": "global", "Policy": json.dumps(policy)})
    got_policy = ctl.get_multi_region_access_point_policy(AccountId=account, Name="global")["Policy"]
    assert json.loads(got_policy["Established"]["Policy"]) == policy
    assert not ctl.get_multi_region_access_point_policy_status(AccountId=account, Name="global")["Established"]["IsPublic"]
    ctl.delete_multi_region_access_point(AccountId=account, Details={"Name": "global"})
    assert code(lambda: ctl.get_multi_region_access_point(AccountId=account, Name="global")) == "NoSuchMultiRegionAccessPoint"


def test_storage_lens(sandbox):
    _, ctl, account, _ = setup(sandbox)
    config = {"Id": "all", "IsEnabled": True, "AccountLevel": {"BucketLevel": {"ActivityMetrics": {"IsEnabled": True}}},
              "Include": {"Regions": ["us-east-1", "eu-west-1"]}}
    ctl.put_storage_lens_configuration(ConfigId="all", AccountId=account, StorageLensConfiguration=config,
                                       Tags=[{"Key": "a", "Value": "1"}])
    got = ctl.get_storage_lens_configuration(ConfigId="all", AccountId=account)["StorageLensConfiguration"]
    assert got["Include"]["Regions"] == ["us-east-1", "eu-west-1"]
    assert got["AccountLevel"]["BucketLevel"]["ActivityMetrics"]["IsEnabled"]
    arn = got["StorageLensArn"]
    listed = ctl.list_storage_lens_configurations(AccountId=account)["StorageLensConfigurationList"]
    assert [(c["Id"], c["StorageLensArn"], c["IsEnabled"]) for c in listed] == [("all", arn, True)]
    tags = lambda: ctl.get_storage_lens_configuration_tagging(ConfigId="all", AccountId=account)["Tags"]
    assert tags() == [{"Key": "a", "Value": "1"}]
    ctl.put_storage_lens_configuration_tagging(ConfigId="all", AccountId=account, Tags=[{"Key": "b", "Value": "2"}])
    assert tags() == [{"Key": "b", "Value": "2"}]
    ctl.delete_storage_lens_configuration_tagging(ConfigId="all", AccountId=account)
    assert tags() == []
    ctl.delete_storage_lens_configuration(ConfigId="all", AccountId=account)
    assert code(lambda: ctl.get_storage_lens_configuration(ConfigId="all", AccountId=account)) == "NoSuchConfiguration"
