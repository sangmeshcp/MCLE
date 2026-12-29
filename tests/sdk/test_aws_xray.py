# verifies(L2): aws/xray: PutTraceSegments, PutTelemetryRecords, GetTraceSummaries, BatchGetTraces, GetServiceGraph, GetTraceGraph
# verifies(L2): aws/xray: CreateSamplingRule, UpdateSamplingRule, DeleteSamplingRule, GetSamplingRules, GetSamplingTargets
# verifies(L2): aws/xray: CreateGroup, GetGroup, GetGroups, UpdateGroup, DeleteGroup, TagResource, UntagResource, ListTagsForResource
# verifies(L2): aws/xray: GetEncryptionConfig, PutEncryptionConfig
"""AWS X-Ray with boto3."""

import datetime
import json
import os
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from aws_catalogue import client, code, denied, enforce
from conftest import start


def segments(now):
    trace = "1-%08x-%s" % (int(now), "a" * 24)
    front = {
        "name": "front", "id": "1" * 16, "trace_id": trace, "start_time": now, "end_time": now + 2.0,
        "origin": "AWS::EC2::Instance", "user": "alice",
        "http": {"request": {"method": "GET", "url": "https://shop/cart"}, "response": {"status": 200}},
        "annotations": {"tier": "gold", "items": 3},
        "subsegments": [
            {"name": "DynamoDB", "id": "2" * 16, "namespace": "aws", "start_time": now, "end_time": now + 0.5},
            {"name": "back", "id": "3" * 16, "namespace": "remote", "start_time": now, "end_time": now + 1.0},
        ],
    }
    back = {"name": "back", "id": "4" * 16, "trace_id": trace, "parent_id": "3" * 16,
            "start_time": now + 0.1, "end_time": now + 0.9, "fault": True,
            "http": {"response": {"status": 500}}}
    late = {"name": "local", "id": "5" * 16, "trace_id": trace, "parent_id": "4" * 16, "type": "subsegment",
            "start_time": now + 0.2, "end_time": now + 0.3}
    return trace, [front, back, late]


def test_xray_traces(mcle):
    x = client(mcle, "xray", region="eu-west-1")
    now = time.time() - 10
    trace, docs = segments(now)
    bad = {"name": "broken", "id": "zz", "trace_id": trace, "start_time": now}
    put = x.put_trace_segments(TraceSegmentDocuments=[json.dumps(d) for d in docs + [bad]] + ["{"])
    assert [u["ErrorCode"] for u in put["UnprocessedTraceSegments"]] == ["InvalidId", "ParseError"]
    x.put_telemetry_records(TelemetryRecords=[{"Timestamp": now, "SegmentsReceivedCount": 3}])

    window = {"StartTime": now - 60, "EndTime": now + 60}

    def summaries(expression=None, **more):
        extra = {"FilterExpression": expression} if expression else {}
        return x.get_trace_summaries(**window, **extra, **more)["TraceSummaries"]

    [s] = summaries()
    assert s["Id"] == trace and s["ResponseTime"] == 2.0 and s["HasFault"] and not s["HasError"]
    assert s["Http"]["HttpURL"] == "https://shop/cart" and s["EntryPoint"]["Name"] == "front"
    assert sorted(i["Name"] for i in s["ServiceIds"]) == ["back", "front"]
    assert s["Annotations"]["tier"][0]["AnnotationValue"]["StringValue"] == "gold"
    assert s["Users"][0]["UserName"] == "alice"
    for expression in ('service("back") { fault }', 'edge("front", "back")', "responsetime >= 2 AND !partial",
                       'http.url CONTAINS "cart" AND annotation.tier = "gold"', "annotation[items] > 2",
                       'user = "alice" OR http.status = 599'):
        assert summaries(expression), expression
    for expression in ('service("front") { fault }', "responsetime > 3", "annotation.tier = \"silver\""):
        assert not summaries(expression), expression
    assert code(x.get_trace_summaries, **window, FilterExpression='group.name = "a"') == "InvalidRequestException"
    for basis in ("Event", "Service"):
        assert summaries(TimeRangeType=basis)
    assert not x.get_trace_summaries(StartTime=now - 900, EndTime=now - 800)["TraceSummaries"]

    got = x.batch_get_traces(TraceIds=[trace, "1-00000000-" + "0" * 24])
    assert got["UnprocessedTraceIds"] == ["1-00000000-" + "0" * 24]
    [t] = got["Traces"]
    found = {json.loads(s["Document"])["name"]: json.loads(s["Document"]) for s in t["Segments"]}
    # The independently sent subsegment sits inside its parent.
    assert set(found) == {"front", "back"} and found["back"]["subsegments"][0]["name"] == "local"
    # Another region does not see them.
    assert not client(mcle, "xray").batch_get_traces(TraceIds=[trace])["Traces"]

    for graph in (x.get_service_graph(**window)["Services"], x.get_trace_graph(TraceIds=[trace])["Services"]):
        by = {s["ReferenceId"]: s for s in graph}
        names = {(s["Name"], s.get("Type")) for s in graph}
        assert names == {("front", "client"), ("front", "AWS::EC2::Instance"), ("back", None), ("DynamoDB", "AWS")}
        front = next(s for s in graph if s["Name"] == "front" and s.get("Root"))
        assert sorted(by[e["ReferenceId"]]["Name"] for e in front["Edges"]) == ["DynamoDB", "back"]
        back = next(s for s in graph if s["Name"] == "back")
        assert back["SummaryStatistics"]["FaultStatistics"]["TotalCount"] == 1


def test_xray_sampling_groups_tags_encryption(mcle):
    x = client(mcle, "xray", region="eu-west-2")
    rule = {"RuleName": "web", "Priority": 10, "FixedRate": 0.5, "ReservoirSize": 2, "ServiceName": "*",
            "ServiceType": "*", "Host": "*", "HTTPMethod": "*", "URLPath": "/api/*", "ResourceARN": "*",
            "Version": 1}
    made = x.create_sampling_rule(SamplingRule=rule, Tags=[{"Key": "env", "Value": "t"}])["SamplingRuleRecord"]
    arn = made["SamplingRule"]["RuleARN"]
    assert arn == "arn:aws:xray:eu-west-2:000000000000:sampling-rule/web"
    assert code(x.create_sampling_rule, SamplingRule=rule) == "InvalidRequestException"
    names = [r["SamplingRule"]["RuleName"] for r in x.get_sampling_rules()["SamplingRuleRecords"]]
    assert names == ["web", "Default"]
    updated = x.update_sampling_rule(SamplingRuleUpdate={"RuleARN": arn, "FixedRate": 0.25, "Priority": 5})
    assert updated["SamplingRuleRecord"]["SamplingRule"]["FixedRate"] == 0.25
    x.update_sampling_rule(SamplingRuleUpdate={"RuleName": "Default", "ReservoirSize": 7})
    assert code(x.update_sampling_rule, SamplingRuleUpdate={"RuleName": "Default", "Priority": 3}) \
        == "InvalidRequestException"
    assert code(x.delete_sampling_rule, RuleName="Default") == "InvalidRequestException"
    now = datetime.datetime.now(datetime.timezone.utc)
    targets = x.get_sampling_targets(SamplingStatisticsDocuments=[
        {"RuleName": n, "ClientID": "c" * 24, "Timestamp": now, "RequestCount": 1, "SampledCount": 1}
        for n in ("Default", "web", "gone")])
    assert [(t["RuleName"], t["ReservoirQuota"]) for t in targets["SamplingTargetDocuments"]] \
        == [("Default", 7), ("web", 2)]
    assert targets["UnprocessedStatistics"][0]["RuleName"] == "gone"

    group = x.create_group(GroupName="faults", FilterExpression="fault = true",
                           InsightsConfiguration={"InsightsEnabled": True})["Group"]
    assert group["GroupARN"].startswith("arn:aws:xray:eu-west-2:000000000000:group/faults/")
    assert code(x.create_group, GroupName="faults") == "InvalidRequestException"
    assert code(x.create_group, GroupName="bad", FilterExpression="rootcause.fault.entity") == "InvalidRequestException"
    assert x.get_group(GroupARN=group["GroupARN"])["Group"]["InsightsConfiguration"]["InsightsEnabled"]
    x.update_group(GroupName="faults", FilterExpression="error")
    assert [g["FilterExpression"] for g in x.get_groups()["Groups"]] == ["error"]
    now = time.time()
    assert x.get_service_graph(StartTime=now - 60, EndTime=now, GroupName="faults")["Services"] == []

    for resource in (group["GroupARN"], arn):
        x.tag_resource(ResourceARN=resource, Tags=[{"Key": "team", "Value": "a"}])
        x.untag_resource(ResourceARN=resource, TagKeys=["env"])
        assert x.list_tags_for_resource(ResourceARN=resource)["Tags"] == [{"Key": "team", "Value": "a"}]
    assert code(x.list_tags_for_resource, ResourceARN=arn + "x") == "ResourceNotFoundException"

    assert x.get_encryption_config()["EncryptionConfig"]["Type"] == "NONE"
    x.put_encryption_config(Type="KMS", KeyId="alias/aws/xray")
    assert x.get_encryption_config()["EncryptionConfig"]["KeyId"] == "alias/aws/xray"
    assert code(x.put_encryption_config, Type="KMS") == "InvalidRequestException"

    x.delete_group(GroupARN=group["GroupARN"])
    x.delete_sampling_rule(RuleName="web")
    assert code(x.get_group, GroupName="faults") == "InvalidRequestException"


def test_xray_concurrent_tags(mcle):
    x = client(mcle, "xray", region="ap-south-1")
    arn = x.create_group(GroupName="many")["Group"]["GroupARN"]
    threads = [threading.Thread(target=x.tag_resource,
                                kwargs={"ResourceARN": arn, "Tags": [{"Key": f"k{i}", "Value": "v"}]})
               for i in range(20)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    assert len(x.list_tags_for_resource(ResourceARN=arn)["Tags"]) == 20


def test_xray_segments_are_exported_over_otlp():
    spans = []

    class Collector(BaseHTTPRequestHandler):
        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["content-length"])))
            for r in body.get("resourceSpans", []):
                for s in r["scopeSpans"]:
                    spans.extend(s["spans"])
            self.send_response(200)
            self.send_header("content-length", "0")
            self.end_headers()

        def log_message(self, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Collector)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        for url in start({"MCLE_OTLP_ENDPOINT": f"http://127.0.0.1:{server.server_port}"}):
            trace, docs = segments(time.time())
            client(url, "xray").put_trace_segments(TraceSegmentDocuments=[json.dumps(docs[0])])
            deadline = time.time() + 5
            while len(spans) < 3 and time.time() < deadline:
                time.sleep(0.05)
    finally:
        server.shutdown()
    assert {s["traceId"] for s in spans} == {trace[2:10] + trace[11:]}
    assert sorted(s["name"] for s in spans) == ["DynamoDB", "back", "front"]


def test_xray_permissions_under_enforce():
    for url in start():
        arn = "arn:aws:xray:us-east-1:000000000000:"
        [x] = enforce(url, ["xray"], {"Effect": "Allow", "Action": "xray:*",
                                      "Resource": [arn + "group/team-*", arn + "sampling-rule/team-*"]})
        x.create_group(GroupName="team-a")
        x.get_group(GroupName="team-a")
        denied(x.create_group, GroupName="other")
        denied(x.get_group, GroupName="other")
        denied(x.delete_group, GroupARN=arn + "group/other/ABC")
        denied(x.put_trace_segments, TraceSegmentDocuments=["{}"])
        x.delete_group(GroupName="team-a")
