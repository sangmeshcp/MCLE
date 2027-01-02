# verifies(L2): aws/s3: SelectObjectContent
"""S3 Select over boto3, and the directory bucket listing."""
import gzip
import json

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

from test_aws_iam_resources import client

CSV = 'name,age,city\nann,31,"Lyon, FR"\nbob,25,Kyiv\ncat,40,Oslo\n'


@pytest.fixture()
def s3(mcle):
    s3 = client(mcle, "s3")
    try:
        s3.create_bucket(Bucket="select-data")
    except s3.exceptions.BucketAlreadyOwnedByYou:
        pass
    s3.put_object(Bucket="select-data", Key="people.csv", Body=CSV)
    return s3


def select(s3, sql, key="people.csv", input=None, output=None):
    response = s3.select_object_content(
        Bucket="select-data", Key=key, ExpressionType="SQL", Expression=sql,
        InputSerialization=input or {"CSV": {"FileHeaderInfo": "USE"}},
        OutputSerialization=output or {"CSV": {}})
    events = list(response["Payload"])
    assert "End" in events[-1]
    return b"".join(e["Records"]["Payload"] for e in events if "Records" in e).decode()


def test_csv(s3):
    assert select(s3, "SELECT * FROM S3Object s LIMIT 2") == 'ann,31,"Lyon, FR"\nbob,25,Kyiv\n'
    assert select(s3, "SELECT s.name, s._2 FROM S3Object s WHERE CAST(s.age AS INT) > 30") == "ann,31\ncat,40\n"
    assert select(s3, "SELECT count(*), avg(CAST(age AS INT)), max(CAST(age AS INT)) FROM S3Object") == "3,32.0,40\n"
    assert select(s3, "SELECT upper(name) AS n FROM S3Object WHERE city LIKE '%,%' OR name IN ('bob')",
                  output={"JSON": {}}) == '{"n":"ANN"}\n{"n":"BOB"}\n'
    assert select(s3, "SELECT _1 FROM S3Object", input={"CSV": {"FileHeaderInfo": "IGNORE"}}) == "ann\nbob\ncat\n"
    s3.put_object(Bucket="select-data", Key="people.csv.gz", Body=gzip.compress(CSV.encode()))
    assert select(s3, "SELECT name FROM S3Object LIMIT 1", key="people.csv.gz",
                  input={"CSV": {"FileHeaderInfo": "USE"}, "CompressionType": "GZIP"}) == "ann\n"


def test_json(s3):
    lines = [{"z": 1, "a": {"tags": ["x", "y"]}, "ok": True}, {"z": 2.50, "ok": False}]
    s3.put_object(Bucket="select-data", Key="a.json", Body="\n".join(json.dumps(v) for v in lines))
    kind = {"JSON": {"Type": "LINES"}}
    out = {"JSON": {}}
    # Members stay in the order the object has them.
    assert select(s3, "SELECT * FROM S3Object WHERE ok = true", "a.json", kind, out) == \
        '{"z":1,"a":{"tags":["x","y"]},"ok":true}\n'
    assert select(s3, "SELECT s.a.tags[1] AS second, s.z FROM S3Object[*] s", "a.json", kind, out) == \
        '{"second":"y","z":1}\n{"z":2.5}\n'
    assert select(s3, "SELECT * FROM S3Object[*].a.tags[*]", "a.json", kind, out) == '{"_1":"x"}\n{"_1":"y"}\n'
    assert select(s3, "SELECT sum(z) FROM S3Object WHERE a IS MISSING", "a.json", kind, {"CSV": {}}) == "2.5\n"


def test_refusals(s3):
    for sql, code in [
        ("SELECT * FROM S3Object WHERE age > 30", "InvalidDataType"),
        ("SELECT nope FROM S3Object", "EvaluatorBindingDoesNotExist"),
        ("SELECT * FROM S3Object ORDER BY name", "ParseUnexpectedToken"),
        ("SELECT date_add(day, 1, name) FROM S3Object", "UnsupportedFunction"),
        ("SELECT " + "(" * 2000 + "1" + ")" * 2000 + " FROM S3Object", "ParseUnsupportedSyntax"),
    ]:
        with pytest.raises(ClientError) as e:
            select(s3, sql)
        assert e.value.response["Error"]["Code"] == code, sql
    with pytest.raises(ClientError) as e:
        select(s3, "SELECT * FROM S3Object", input={"Parquet": {}})
    assert e.value.response["Error"]["Code"] == "InvalidDataSource"


def test_directory_buckets_are_listed_apart(mcle):
    # An address rather than a name, so the client cannot put the bucket in the host.
    mcle = mcle.replace("localhost", "127.0.0.1")
    s3 = boto3.client("s3", endpoint_url=mcle, aws_access_key_id="test", aws_secret_access_key="test",
                      region_name="us-east-1",
                      config=Config(s3={"addressing_style": "path"}, retries={"max_attempts": 1}))
    s3.create_bucket(Bucket="plain-for-listing")
    name = "fast--use1-az4--x-s3"
    creator = boto3.client("s3", endpoint_url=mcle, aws_access_key_id="test", aws_secret_access_key="test",
                           region_name="us-east-1",
                           config=Config(s3={"addressing_style": "path", "disable_s3_express_session_auth": True},
                                         retries={"max_attempts": 1}))
    creator.create_bucket(Bucket=name, CreateBucketConfiguration={
        "Location": {"Type": "AvailabilityZone", "Name": "use1-az4"},
        "Bucket": {"Type": "Directory", "DataRedundancy": "SingleAvailabilityZone"}})
    directory = [b["Name"] for b in s3.list_directory_buckets()["Buckets"]]
    general = [b["Name"] for b in s3.list_buckets()["Buckets"]]
    assert directory == [name] and name not in general and "plain-for-listing" in general
