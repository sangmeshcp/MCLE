# verifies(L2): aws/lambda: CreateFunction, GetFunction, GetFunctionConfiguration, ListFunctions, UpdateFunctionConfiguration, UpdateFunctionCode, DeleteFunction
# verifies(L2): aws/lambda: Invoke, InvokeAsync, PublishVersion, ListVersionsByFunction, CreateAlias, GetAlias, UpdateAlias, DeleteAlias, ListAliases
# verifies(L2): aws/lambda: PutFunctionConcurrency, GetFunctionConcurrency, DeleteFunctionConcurrency, AddPermission, GetPolicy, RemovePermission
# verifies(L2): aws/lambda: ListTags, TagResource, UntagResource, GetAccountSettings
import base64
import io
import json
import time
import zipfile

import boto3
import pytest
from botocore.exceptions import ClientError

ROLE = "arn:aws:iam::000000000000:role/fn"


def client(sandbox, name):
    url, sb = sandbox
    return boto3.client(name, endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def zipped(files):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        for name, src in files.items():
            z.writestr(name, src)
    return buf.getvalue()


PY = """
import json, os
import boto3

def handler(event, context):
    print("event", json.dumps(event))
    if event.get("fail"):
        raise RuntimeError("boom")
    if event.get("s3"):
        s3 = boto3.client("s3")
        s3.put_object(Bucket=event["s3"], Key="from-lambda", Body=b"hi")
    return {"version": os.environ["AWS_LAMBDA_FUNCTION_VERSION"], "stage": os.environ.get("STAGE"),
            "rid": context.aws_request_id, "input": event.get("x")}
"""


def invoke(lam, name, payload, **kw):
    r = lam.invoke(FunctionName=name, Payload=json.dumps(payload).encode(), **kw)
    return r, json.loads(r["Payload"].read() or b"null")


def test_create_invoke_and_errors(sandbox):
    lam = client(sandbox, "lambda")
    fn = lam.create_function(FunctionName="echo", Runtime="python3.12", Role=ROLE, Handler="app.handler",
                             Code={"ZipFile": zipped({"app.py": PY})}, Environment={"Variables": {"STAGE": "dev"}},
                             Timeout=5, Tags={"team": "a"})
    assert fn["State"] == "Active" and fn["CodeSize"] > 0 and fn["Runtime"] == "python3.12"
    assert lam.get_function(FunctionName="echo")["Configuration"]["CodeSha256"] == fn["CodeSha256"]

    r, out = invoke(lam, "echo", {"x": 1}, LogType="Tail")
    assert r["StatusCode"] == 200 and "FunctionError" not in r
    assert out["version"] == "$LATEST" and out["stage"] == "dev" and out["input"] == 1
    log = base64.b64decode(r["LogResult"]).decode()
    assert "START RequestId:" in log and 'event {"x": 1}' in log and "REPORT RequestId:" in log

    r, out = invoke(lam, "echo", {"fail": True})
    assert r["FunctionError"] == "Unhandled"
    assert (out["errorType"], out["errorMessage"]) == ("RuntimeError", "boom")

    assert lam.invoke(FunctionName="echo", InvocationType="Event", Payload=b"{}")["StatusCode"] == 202
    assert lam.invoke(FunctionName="echo", InvocationType="DryRun")["StatusCode"] == 204
    assert lam.invoke_async(FunctionName="echo", InvokeArgs=b"{}")["Status"] == 202
    with pytest.raises(ClientError) as e:
        lam.invoke(FunctionName="echo", Payload=b"not json")
    assert e.value.response["Error"]["Code"] == "InvalidRequestContentException"
    with pytest.raises(ClientError) as e:
        lam.invoke(FunctionName="missing", Payload=b"{}")
    assert e.value.response["Error"]["Code"] == "ResourceNotFoundException"

    lam.update_function_configuration(FunctionName="echo", Environment={"Variables": {"STAGE": "prod"}})
    assert invoke(lam, "echo", {})[1]["stage"] == "prod"
    assert "echo" in [f["FunctionName"] for f in lam.list_functions()["Functions"]]

    lam.update_function_configuration(FunctionName="echo", Timeout=1)
    slow = "import time\ndef handler(e, c):\n    time.sleep(3)\n"
    lam.update_function_code(FunctionName="echo", ZipFile=zipped({"app.py": slow}))
    r, out = invoke(lam, "echo", {})
    assert r["FunctionError"] == "Unhandled" and "Task timed out after 1.00 seconds" in out["errorMessage"]

    lam.delete_function(FunctionName="echo")
    with pytest.raises(ClientError):
        lam.get_function(FunctionName="echo")


def test_function_calls_back_into_the_emulator(sandbox):
    lam, s3 = client(sandbox, "lambda"), client(sandbox, "s3")
    s3.create_bucket(Bucket="fn-out")
    lam.create_function(FunctionName="writer", Runtime="python3.12", Role=ROLE, Handler="app.handler",
                        Code={"ZipFile": zipped({"app.py": PY})}, Timeout=30)
    r, out = invoke(lam, "writer", {"s3": "fn-out"})
    assert "FunctionError" not in r, out
    assert s3.get_object(Bucket="fn-out", Key="from-lambda")["Body"].read() == b"hi"


def test_node_from_s3_versions_and_aliases(sandbox):
    lam, s3 = client(sandbox, "lambda"), client(sandbox, "s3")
    s3.create_bucket(Bucket="code")
    s3.put_object(Bucket="code", Key="v1.zip", Body=zipped({"index.mjs": "export const handler = async () => 'v1';\n"}))
    lam.create_function(FunctionName="node", Runtime="nodejs22.x", Role=ROLE, Handler="index.handler",
                        Code={"S3Bucket": "code", "S3Key": "v1.zip"}, Publish=True, Timeout=30)
    assert invoke(lam, "node", {})[1] == "v1"
    v2 = lam.update_function_code(FunctionName="node", ZipFile=zipped({"index.js": "exports.handler = async () => 'v2';\n"}),
                                  Publish=True)
    assert v2["Version"] == "2" and v2["FunctionArn"].endswith(":node:2")
    assert lam.publish_version(FunctionName="node")["Version"] == "2"
    assert [v["Version"] for v in lam.list_versions_by_function(FunctionName="node")["Versions"]] == ["$LATEST", "1", "2"]
    assert invoke(lam, "node", {}, Qualifier="1")[1] == "v1"
    assert invoke(lam, "node:2", {})[1] == "v2"
    assert lam.get_function_configuration(FunctionName="node", Qualifier="1")["Version"] == "1"

    alias = lam.create_alias(FunctionName="node", Name="live", FunctionVersion="1", Description="prod")
    assert alias["AliasArn"].endswith(":node:live")
    with pytest.raises(ClientError) as e:
        lam.create_alias(FunctionName="node", Name="live", FunctionVersion="1")
    assert e.value.response["Error"]["Code"] == "ResourceConflictException"
    r, out = invoke(lam, "node", {}, Qualifier="live")
    assert (out, r["ExecutedVersion"]) == ("v1", "1")
    lam.update_alias(FunctionName="node", Name="live", FunctionVersion="2")
    assert lam.get_alias(FunctionName="node", Name="live")["FunctionVersion"] == "2"
    assert invoke(lam, "node", {}, Qualifier="live")[1] == "v2"
    assert [a["Name"] for a in lam.list_aliases(FunctionName="node")["Aliases"]] == ["live"]
    with pytest.raises(ClientError) as e:
        lam.delete_function(FunctionName="node", Qualifier="2")
    assert e.value.response["Error"]["Code"] == "ResourceConflictException"
    lam.delete_alias(FunctionName="node", Name="live")
    lam.delete_function(FunctionName="node", Qualifier="1")
    assert [v["Version"] for v in lam.list_versions_by_function(FunctionName="node")["Versions"]] == ["$LATEST", "2"]


def test_concurrency_permissions_tags_and_settings(sandbox):
    lam = client(sandbox, "lambda")
    fn = lam.create_function(FunctionName="t", Runtime="python3.12", Role=ROLE, Handler="app.handler",
                             Code={"ZipFile": zipped({"app.py": "def handler(e, c): return 1\n"})})
    lam.put_function_concurrency(FunctionName="t", ReservedConcurrentExecutions=0)
    assert lam.get_function_concurrency(FunctionName="t")["ReservedConcurrentExecutions"] == 0
    with pytest.raises(ClientError) as e:
        lam.invoke(FunctionName="t", Payload=b"{}")
    assert e.value.response["Error"]["Code"] == "TooManyRequestsException"
    lam.delete_function_concurrency(FunctionName="t")
    assert json.loads(lam.invoke(FunctionName="t")["Payload"].read()) == 1

    lam.add_permission(FunctionName="t", StatementId="s3", Action="lambda:InvokeFunction",
                       Principal="s3.amazonaws.com", SourceArn="arn:aws:s3:::b")
    policy = json.loads(lam.get_policy(FunctionName="t")["Policy"])
    assert policy["Statement"][0]["Principal"] == {"Service": "s3.amazonaws.com"}
    lam.remove_permission(FunctionName="t", StatementId="s3")
    with pytest.raises(ClientError):
        lam.get_policy(FunctionName="t")

    lam.tag_resource(Resource=fn["FunctionArn"], Tags={"a": "1", "b": "2"})
    lam.untag_resource(Resource=fn["FunctionArn"], TagKeys=["b"])
    assert lam.list_tags(Resource=fn["FunctionArn"])["Tags"] == {"a": "1"}
    client(sandbox, "cloudfront").create_function(
        Name="edge", FunctionConfig={"Comment": "", "Runtime": "cloudfront-js-2.0"},
        FunctionCode=b"function handler(event) { return event.request; }")
    usage = lam.get_account_settings()["AccountUsage"]
    assert (usage["FunctionCount"], usage["TotalCodeSize"]) == (1, fn["CodeSize"])


SINK = """
import json, boto3

def handler(event, context):
    rec = (event.get("Records") or [{}])[0]
    source = rec.get("eventSource") or rec.get("EventSource") or event.get("source") or "unknown"
    boto3.client("s3").put_object(Bucket="sink", Key=source + "/" + context.aws_request_id, Body=json.dumps(event).encode())
    return {"batchItemFailures": []}
"""


def wait_for(fn, timeout=15):
    deadline = time.time() + timeout
    while time.time() < deadline:
        v = fn()
        if v:
            return v
        time.sleep(0.2)
    raise AssertionError("timed out")


# verifies(L2): aws/lambda: CreateEventSourceMapping, GetEventSourceMapping, ListEventSourceMappings, UpdateEventSourceMapping, DeleteEventSourceMapping
def test_triggers(sandbox):
    lam, s3, sqs, sns, events = (client(sandbox, n) for n in ("lambda", "s3", "sqs", "sns", "events"))
    s3.create_bucket(Bucket="sink")
    fn = lam.create_function(FunctionName="sink", Runtime="python3.12", Role=ROLE, Handler="app.handler",
                             Code={"ZipFile": zipped({"app.py": SINK})}, Timeout=30)["FunctionArn"]

    def objects(prefix):
        return [json.loads(s3.get_object(Bucket="sink", Key=o["Key"])["Body"].read())
                for o in s3.list_objects_v2(Bucket="sink", Prefix=prefix).get("Contents", [])]

    q = sqs.create_queue(QueueName="in")["QueueUrl"]
    qarn = sqs.get_queue_attributes(QueueUrl=q, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]
    esm = lam.create_event_source_mapping(EventSourceArn=qarn, FunctionName="sink", BatchSize=5)
    assert esm["State"] == "Creating" and esm["BatchSize"] == 5
    assert lam.get_event_source_mapping(UUID=esm["UUID"])["State"] == "Enabled"
    assert [m["UUID"] for m in lam.list_event_source_mappings(FunctionName="sink")["EventSourceMappings"]] == [esm["UUID"]]
    sqs.send_message(QueueUrl=q, MessageBody="hello")
    got = wait_for(lambda: objects("aws:sqs/"))
    assert got[0]["Records"][0]["body"] == "hello" and got[0]["Records"][0]["eventSourceARN"] == qarn
    wait_for(lambda: sqs.get_queue_attributes(QueueUrl=q, AttributeNames=["All"])["Attributes"]["ApproximateNumberOfMessagesNotVisible"] == "0")
    lam.update_event_source_mapping(UUID=esm["UUID"], Enabled=False)
    assert lam.get_event_source_mapping(UUID=esm["UUID"])["State"] == "Disabled"
    lam.delete_event_source_mapping(UUID=esm["UUID"])
    with pytest.raises(ClientError):
        lam.get_event_source_mapping(UUID=esm["UUID"])

    topic = sns.create_topic(Name="t")["TopicArn"]
    sns.subscribe(TopicArn=topic, Protocol="lambda", Endpoint=fn)
    sns.publish(TopicArn=topic, Message="via sns", Subject="s")
    got = wait_for(lambda: objects("aws:sns/"))
    assert got[0]["Records"][0]["Sns"]["Message"] == "via sns" and got[0]["Records"][0]["Sns"]["TopicArn"] == topic

    s3.create_bucket(Bucket="uploads")
    s3.put_bucket_notification_configuration(Bucket="uploads", NotificationConfiguration={
        "LambdaFunctionConfigurations": [{"LambdaFunctionArn": fn, "Events": ["s3:ObjectCreated:*"]}]})
    s3.put_object(Bucket="uploads", Key="a.txt", Body=b"x")
    got = wait_for(lambda: objects("aws:s3/"))
    assert got[0]["Records"][0]["s3"]["object"]["key"] == "a.txt"

    events.put_rule(Name="r", EventPattern=json.dumps({"source": ["app"]}))
    events.put_targets(Rule="r", Targets=[{"Id": "1", "Arn": fn}])
    events.put_events(Entries=[{"Source": "app", "DetailType": "t", "Detail": json.dumps({"k": 1})}])
    got = wait_for(lambda: objects("app/"))
    assert got[0]["detail"] == {"k": 1}


def test_a_package_that_unpacks_past_the_limit_is_refused(sandbox):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        with z.open("zeros", "w") as f:
            for _ in range(251):
                f.write(bytes(1 << 20))
    with pytest.raises(ClientError) as e:
        client(sandbox, "lambda").create_function(
            FunctionName="bomb", Runtime="python3.12", Role=ROLE, Handler="app.handler",
            Code={"ZipFile": buf.getvalue()})
    assert e.value.response["Error"]["Code"] == "InvalidParameterValueException"
    assert "262144000" in e.value.response["Error"]["Message"]
