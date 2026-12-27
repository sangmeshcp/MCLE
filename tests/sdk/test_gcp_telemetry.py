# verifies(L2): gcp/logging: entries.write, entries.list, projects.logs.list, projects.logs.delete
# verifies(L2): gcp/logging: projects.metrics.create, projects.metrics.get, projects.metrics.list, projects.metrics.update, projects.metrics.delete
# verifies(L2): gcp/monitoring: projects.timeSeries.create, projects.timeSeries.list
# verifies(L2): gcp/monitoring: projects.metricDescriptors.create, projects.metricDescriptors.get, projects.metricDescriptors.list
# verifies(L2): gcp/monitoring: projects.monitoredResourceDescriptors.list
# verifies(L2): gcp/cloudtrace: projects.traces.batchWrite, projects.traces.spans.createSpan
# verifies(L2): gcp/cloudtracev1: projects.patchTraces, projects.traces.get, projects.traces.list
"""Cloud Logging entries, log-based metrics, Cloud Monitoring time series and Cloud Trace.

The Logging and Monitoring GAPIC clients are gRPC-only, so Logging uses google-cloud-logging's
JSON API client and Monitoring the discovery client built from the vendored spec.
"""
import datetime as dt
import pathlib
import time
import uuid

import httplib2
import pytest
from google.api_core import exceptions as ex
from google.auth.credentials import AnonymousCredentials
from google.cloud import logging as gcl
from google.cloud.logging import Resource
from google.api_core.client_options import ClientOptions
from google.cloud import trace_v1, trace_v2
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

SPECS = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api"


@pytest.fixture
def project():
    return "p" + uuid.uuid4().hex[:8]


def monitoring(mcle):
    doc = (SPECS / "monitoring.v3.json").read_text()
    return build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": mcle + "/"})


def rfc(t):
    return dt.datetime.fromtimestamp(t, dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def test_logging_entries_and_metrics(mcle, project):
    client = gcl.Client(project=project, credentials=AnonymousCredentials(), _use_grpc=False,
                        client_options={"api_endpoint": mcle})
    metric = client.metric("errors", filter_="severity>=ERROR", description="d")
    metric.create()
    got = client.metric("errors")
    got.reload()
    assert got.filter_ == "severity>=ERROR"
    metric.description = "d2"
    metric.update()
    assert [(m.name, m.description) for m in client.list_metrics()] == [("errors", "d2")]

    vm = Resource(type="gce_instance", labels={"zone": "us-a"})
    now = dt.datetime.now(dt.timezone.utc)
    web = client.logger("app/web", labels={"env": "dev"}, resource=vm)
    web.log_text("started", severity="INFO", timestamp=now)
    web.log_struct({"user": "bob", "ms": 120}, severity="ERROR", timestamp=now + dt.timedelta(seconds=1))
    client.logger("audit").log_text("denied", severity="WARNING", resource=Resource(type="global", labels={}),
                                     timestamp=now + dt.timedelta(seconds=2))

    # The client also writes a diagnostic entry without a severity.
    got = [e for e in client.list_entries(resource_names=[f"projects/{project}"]) if e.severity]
    assert [e.severity for e in got] == ["INFO", "ERROR", "WARNING"]
    assert got[0].labels["env"] == "dev" and got[0].resource.labels["zone"] == "us-a"
    assert got[0].insert_id and got[0].received_timestamp
    got = list(client.list_entries(resource_names=[f"projects/{project}"], order_by=gcl.DESCENDING,
                                   filter_='severity>=WARNING AND resource.type="gce_instance"'))
    assert [e.payload["user"] for e in got] == ["bob"]
    got = list(client.list_entries(resource_names=[f"projects/{project}"],
                                   filter_=f'logName="projects/{project}/logs/audit" OR jsonPayload.ms>100'))
    assert len(got) == 2
    with pytest.raises(ex.BadRequest):
        list(client.list_entries(resource_names=[f"projects/{project}"], filter_='textPayload=~"x"'))

    def logs():
        return client._connection.api_request(method="GET", path=f"/projects/{project}/logs")["logNames"]

    assert logs() == [f"projects/{project}/logs/app%2Fweb", f"projects/{project}/logs/audit"]
    client.logger("audit").delete()
    assert logs() == [f"projects/{project}/logs/app%2Fweb"]

    series = monitoring(mcle).projects().timeSeries().list(
        name=f"projects/{project}", filter='metric.type="logging.googleapis.com/user/errors"',
        **{"interval_startTime": rfc(now.timestamp() - 60), "interval_endTime": rfc(now.timestamp() + 60),
           "aggregation_alignmentPeriod": "3600s", "aggregation_perSeriesAligner": "ALIGN_SUM"}).execute()
    assert [(s["resource"]["type"], [p["value"]["int64Value"] for p in s["points"]])
            for s in series["timeSeries"]] == [("gce_instance", ["1"])]

    metric.delete()
    assert list(client.list_metrics()) == []


def test_monitoring_time_series(mcle, project):
    api = monitoring(mcle).projects()
    parent = f"projects/{project}"
    desc = api.metricDescriptors().create(name=parent, body={
        "type": "custom.googleapis.com/app/latency", "metricKind": "GAUGE", "valueType": "DOUBLE",
        "description": "latency"}).execute()
    assert desc["name"] == f"{parent}/metricDescriptors/custom.googleapis.com/app/latency"
    assert api.metricDescriptors().get(name=desc["name"]).execute()["description"] == "latency"
    with pytest.raises(HttpError) as e:
        api.metricDescriptors().create(name=parent, body={"type": "compute.googleapis.com/x"}).execute()
    assert e.value.resp.status == 400

    now = int(time.time())

    def point(metric, labels, end, value):
        return {"metric": {"type": metric, "labels": labels},
                "resource": {"type": "global", "labels": {"project_id": project}},
                "points": [{"interval": {"endTime": rfc(end)}, "value": value}]}

    for i, (host, v) in enumerate([("a", 10.0), ("b", 30.0), ("a", 20.0)]):
        api.timeSeries().create(name=parent, body={"timeSeries": [
            point("custom.googleapis.com/app/latency", {"host": host}, now - 30 + i, {"doubleValue": v})]}).execute()
    api.timeSeries().create(name=parent, body={"timeSeries": [
        point("custom.googleapis.com/app/requests", {}, now, {"int64Value": "7"})]}).execute()

    window = {"interval_startTime": rfc(now - 120), "interval_endTime": rfc(now + 1)}

    def series(flt, **kw):
        return api.timeSeries().list(name=parent, filter=flt, **window, **kw).execute().get("timeSeries", [])

    raw = series('metric.type="custom.googleapis.com/app/latency" AND metric.labels.host="a"')
    assert [[p["value"]["doubleValue"] for p in s["points"]] for s in raw] == [[20.0, 10.0]]
    agg = series('metric.type=starts_with("custom.googleapis.com/app/lat")',
                 aggregation_alignmentPeriod="600s", aggregation_perSeriesAligner="ALIGN_MEAN",
                 aggregation_crossSeriesReducer="REDUCE_MAX", aggregation_groupByFields=["resource.type"])
    assert [(s["resource"]["type"], s["points"][0]["value"]["doubleValue"]) for s in agg] == [("global", 30.0)]
    assert agg[0]["points"][0]["interval"] == {
        "startTime": rfc(now + 1 - 600), "endTime": window["interval_endTime"]}
    heads = series('metric.type="custom.googleapis.com/app/latency"', view="HEADERS")
    assert sorted(s["metric"]["labels"]["host"] for s in heads) == ["a", "b"] and not heads[0]["points"]
    ints = series('metric.type="custom.googleapis.com/app/requests"')
    assert ints[0]["points"][0]["value"]["int64Value"] == "7"
    with pytest.raises(HttpError):
        series('resource.type="global"')

    types = [d["type"] for d in api.metricDescriptors().list(
        name=parent, filter='metric.type=starts_with("custom.")').execute()["metricDescriptors"]]
    assert types == ["custom.googleapis.com/app/latency", "custom.googleapis.com/app/requests"]
    api.metricDescriptors().delete(name=desc["name"]).execute()
    with pytest.raises(HttpError) as e:
        api.metricDescriptors().delete(name=desc["name"]).execute()
    assert e.value.resp.status == 404

    res = [r["type"] for r in api.monitoredResourceDescriptors().list(name=parent).execute()["resourceDescriptors"]]
    assert "gce_instance" in res
    got = api.monitoredResourceDescriptors().get(name=f"{parent}/monitoredResourceDescriptors/k8s_container").execute()
    assert got["displayName"] == "Kubernetes Container"


def test_cloud_trace(mcle, project):
    kw = dict(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))
    v2 = trace_v2.TraceServiceClient(**kw)
    v1 = trace_v1.TraceServiceClient(**kw)
    tid = uuid.uuid4().hex
    now = dt.datetime.now(dt.timezone.utc)

    def span(sid, name, start, ms, parent=None, **extra):
        s = trace_v2.Span(name=f"projects/{project}/traces/{tid}/spans/{sid}", span_id=sid,
                          display_name=trace_v2.TruncatableString(value=name),
                          start_time=now + dt.timedelta(milliseconds=start),
                          end_time=now + dt.timedelta(milliseconds=start + ms), **extra)
        if parent:
            s.parent_span_id = parent
        return s

    root = span("00000000000000a1", "GET /orders", 0, 250, span_kind=trace_v2.Span.SpanKind.SERVER,
                attributes=trace_v2.Span.Attributes(attribute_map={
                    "/http/method": trace_v2.AttributeValue(string_value=trace_v2.TruncatableString(value="GET"))}))
    v2.batch_write_spans(name=f"projects/{project}", spans=[root, span("00000000000000b2", "db.query", 10, 50, "00000000000000a1")])
    made = v2.create_span(request=span("00000000000000c3", "cache.get", 70, 5, "00000000000000a1"))
    assert made.display_name.value == "cache.get"
    with pytest.raises(ex.BadRequest):
        v2.batch_write_spans(name=f"projects/{project}", spans=[trace_v2.Span(name="bad", span_id="x")])

    got = v1.get_trace(project_id=project, trace_id=tid)
    assert sorted(s.name for s in got.spans) == ["GET /orders", "cache.get", "db.query"]
    by = {s.name: s for s in got.spans}
    assert by["db.query"].parent_span_id == by["GET /orders"].span_id == 0xa1
    assert by["GET /orders"].kind == trace_v1.TraceSpan.SpanKind.RPC_SERVER
    assert by["GET /orders"].labels["/http/method"] == "GET"

    other = uuid.uuid4().hex
    v1.patch_traces(project_id=project, traces=trace_v1.Traces(traces=[trace_v1.Trace(
        project_id=project, trace_id=other, spans=[trace_v1.TraceSpan(
            span_id=7, name="POST /pay", kind=trace_v1.TraceSpan.SpanKind.RPC_SERVER,
            start_time=now + dt.timedelta(seconds=1), end_time=now + dt.timedelta(seconds=3),
            labels={"/http/method": "POST"})])]))

    listed = list(v1.list_traces(request={"project_id": project}))
    assert [t.trace_id for t in listed] == [tid, other] and not listed[0].spans
    roots = list(v1.list_traces(request={"project_id": project, "view": "ROOTSPAN", "order_by": "duration desc"}))
    assert [t.spans[0].name for t in roots] == ["POST /pay", "GET /orders"]
    assert [t.trace_id for t in v1.list_traces(request={"project_id": project, "filter": "root:GET latency:200ms"})] == [tid]
    assert [t.trace_id for t in v1.list_traces(request={"project_id": project, "filter": "/http/method:POST"})] == [other]
    with pytest.raises(ex.NotFound):
        v1.get_trace(project_id="elsewhere", trace_id=tid)
