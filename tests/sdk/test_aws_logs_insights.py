# verifies(L2): aws/logs: StartQuery, GetQueryResults, StopQuery, DescribeQueries
# verifies(L2): aws/logs: ListLogGroups, UntagLogGroup, AssociateKmsKey, DisassociateKmsKey
# verifies(L2): aws/logs: PutDestination, PutDestinationPolicy, DescribeDestinations, DeleteDestination
# verifies(L1): aws/logs: PutDataProtectionPolicy, GetDataProtectionPolicy, DeleteDataProtectionPolicy
"""CloudWatch Logs Insights, destinations and log group settings."""
import json
import time

from aws_catalogue import client, code

KEY = "arn:aws:kms:us-west-1:000000000000:key/1"


def rows(result):
    return [{c["field"]: c["value"] for c in row if c["field"] != "@ptr"} for row in result["results"]]


def test_insights_queries(mcle):
    logs = client(mcle, "logs", region="us-west-1")
    logs.create_log_group(logGroupName="/app/api")
    logs.create_log_stream(logGroupName="/app/api", logStreamName="s1")
    now = int(time.time() * 1000)
    messages = [{"level": "info", "ms": 5}, {"level": "error", "ms": 90}, {"level": "error", "ms": 110}]
    events = [{"timestamp": now - 3000 + i, "message": json.dumps(m)} for i, m in enumerate(messages)]
    events.append({"timestamp": now, "message": "user=bo action=login"})
    logs.put_log_events(logGroupName="/app/api", logStreamName="s1", logEvents=events)

    def query(text, **kw):
        args = {"logGroupName": "/app/api", "startTime": now // 1000 - 60, "endTime": now // 1000 + 60, **kw}
        started = logs.start_query(queryString=text, **args)
        done = logs.get_query_results(queryId=started["queryId"])
        assert done["status"] == "Complete"
        return done

    raw = query("fields @message | limit 2")
    assert [r["@message"] for r in rows(raw)][0] == "user=bo action=login"
    assert raw["statistics"]["recordsScanned"] == 4
    stats = query("filter level = 'error' | stats count(*) as n, avg(ms) as mean by level")
    assert rows(stats) == [{"level": "error", "n": "2", "mean": "100"}]
    assert stats["statistics"]["recordsMatched"] == 2
    parsed = query('parse @message "user=* action=*" as u, a | filter ispresent(u) | display u, a')
    assert rows(parsed) == [{"u": "bo", "a": "login"}]
    ordered = query("filter @message like /level/ | sort ms asc | display ms | dedup ms")
    assert [r["ms"] for r in rows(ordered)] == ["5", "90", "110"]
    assert len(rows(query("fields ms", limit=1))) == 1
    query("fields @message")
    latest = logs.describe_queries(logGroupName="/app/api")["queries"]
    first = logs.get_query_results(queryId=latest[0]["queryId"], maxItems=1)
    assert len(first["results"]) == 1
    many = logs.start_query(logGroupNames=["/app/api"], queryString="fields ms", startTime=0,
                            endTime=now // 1000 + 60)
    assert len(logs.get_query_results(queryId=many["queryId"])["results"]) == 4

    window = {"startTime": 0, "endTime": now // 1000, "logGroupName": "/app/api"}
    assert code(logs.start_query, queryString="fields @message | pattern @message", **window) \
        == "MalformedQueryException"
    assert code(logs.start_query, queryString="fields @message", startTime=0, endTime=1,
                logGroupName="/nope") == "ResourceNotFoundException"
    listed = logs.describe_queries(status="Complete")["queries"]
    assert listed and listed[0]["status"] == "Complete"
    assert code(logs.stop_query, queryId=listed[0]["queryId"]) == "InvalidParameterException"
    assert code(logs.get_query_results, queryId="00000000") == "ResourceNotFoundException"


def test_groups_and_destinations(mcle):
    logs = client(mcle, "logs", region="eu-north-1")
    for name in ["/svc/one", "/svc/two", "other"]:
        logs.create_log_group(logGroupName=name)
    names = [g["logGroupName"] for g in logs.list_log_groups(logGroupNamePattern="^/svc")["logGroups"]]
    assert names == ["/svc/one", "/svc/two"]
    assert len(logs.list_log_groups(limit=2)["logGroups"]) == 2

    logs.tag_log_group(logGroupName="other", tags={"a": "1", "b": "2"})
    logs.untag_log_group(logGroupName="other", tags=["a"])
    assert logs.list_tags_log_group(logGroupName="other")["tags"] == {"b": "2"}
    logs.associate_kms_key(logGroupName="other", kmsKeyId=KEY)
    group = logs.describe_log_groups(logGroupNamePrefix="other")["logGroups"][0]
    assert group["kmsKeyId"] == KEY
    logs.disassociate_kms_key(logGroupName="other")
    assert "kmsKeyId" not in logs.describe_log_groups(logGroupNamePrefix="other")["logGroups"][0]

    policy = json.dumps({"Name": "p", "Version": "2021-06-01", "Statement": []})
    logs.put_data_protection_policy(logGroupIdentifier="other", policyDocument=policy)
    assert logs.get_data_protection_policy(logGroupIdentifier="other")["policyDocument"] == policy
    logs.delete_data_protection_policy(logGroupIdentifier="other")

    made = logs.put_destination(destinationName="d1", targetArn="arn:aws:kinesis:eu-north-1:000000000000:stream/s",
                                roleArn="arn:aws:iam::000000000000:role/r")["destination"]
    assert made["arn"].endswith(":destination:d1")
    logs.put_destination_policy(destinationName="d1", accessPolicy=json.dumps({"Statement": []}))
    assert logs.describe_destinations(DestinationNamePrefix="d")["destinations"][0]["accessPolicy"]
    logs.delete_destination(destinationName="d1")
    assert code(logs.delete_destination, destinationName="d1") == "ResourceNotFoundException"
