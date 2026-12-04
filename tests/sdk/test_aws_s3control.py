# verifies(L2): aws/s3control: TagResource, ListTagsForResource, UntagResource
import boto3


def test_bucket_tags_through_s3_control(sandbox):
    url, sb = sandbox
    kw = dict(endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"], aws_secret_access_key="x")
    s3 = boto3.client("s3", **kw)
    account = boto3.client("sts", **kw).get_caller_identity()["Account"]
    ctl = boto3.client("s3control", **kw)
    # The endpoint rules prefix the host with the account ID; the emulator is at plain localhost.
    def unprefix(request, **_):
        request.url = request.url.replace(f"//{account}.", "//", 1)
    ctl.meta.events.register("before-send.s3-control", unprefix)
    s3.create_bucket(Bucket="ctl-tags")
    s3.put_bucket_tagging(Bucket="ctl-tags", Tagging={"TagSet": [{"Key": "a", "Value": "1"}]})
    arn = "arn:aws:s3:::ctl-tags"

    assert ctl.list_tags_for_resource(AccountId=account, ResourceArn=arn)["Tags"] == [{"Key": "a", "Value": "1"}]
    ctl.tag_resource(AccountId=account, ResourceArn=arn, Tags=[{"Key": "b", "Value": "2"}, {"Key": "a", "Value": "x"}])
    tags = s3.get_bucket_tagging(Bucket="ctl-tags")["TagSet"]
    assert sorted((t["Key"], t["Value"]) for t in tags) == [("a", "x"), ("b", "2")]
    ctl.untag_resource(AccountId=account, ResourceArn=arn, TagKeys=["a"])
    assert ctl.list_tags_for_resource(AccountId=account, ResourceArn=arn)["Tags"] == [{"Key": "b", "Value": "2"}]
