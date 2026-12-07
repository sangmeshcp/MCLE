# verifies(L2): azure/monitoringestion: Upload
# verifies(L2): azure/loganalyticsdata: Query_Execute, Query_ExecuteWithResourceId, Query_Batch
# verifies(L1): azure/loganalyticsdata: Query_Get, Query_GetWithResourceId, Metadata_Get, Metadata_Post
# verifies(L2): azure/appinsightsdata: Track
# verifies(L1): azure/appinsightsdata: Track_V2
"""Logs Ingestion uploads, Log Analytics KQL queries and Application Insights telemetry."""
import json
import logging
import ssl
import time
import urllib.request
import uuid
from datetime import datetime, timedelta, timezone

import pytest
from azure.core.credentials import AccessToken
from azure.core.exceptions import HttpResponseError
from azure.monitor.ingestion import LogsIngestionClient
from azure.monitor.query import LogsBatchQuery, LogsQueryClient, LogsQueryStatus

WS = "00000000-0000-0000-0000-00000000aaaa"
RES = ("/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg/providers/"
       "Microsoft.OperationalInsights/workspaces/ws")


class _Token:
    def get_token(self, *args, **kwargs):
        return AccessToken("e30.eyJvaWQiOiJ0ZXN0In0.", int(time.time()) + 3600)

    def get_token_info(self, *args, **kwargs):
        return self.get_token()


@pytest.fixture
def clients(mcle_https):
    url, bundle = mcle_https
    return (LogsIngestionClient(url, _Token(), connection_verify=bundle),
            LogsQueryClient(_Token(), endpoint=url + "/v1", connection_verify=bundle))


def rows(result):
    assert result.status == LogsQueryStatus.SUCCESS, result
    t = result.tables[0]
    return [dict(zip(t.columns, r)) for r in t.rows]


def test_ingest_and_query(clients, mcle_https):
    ingest, query = clients
    table = "Orders" + uuid.uuid4().hex[:8] + "_CL"
    now = datetime.now(timezone.utc).replace(microsecond=0)
    logs = [{"TimeGenerated": (now - timedelta(minutes=m)).isoformat(), "Region": r, "Amount": a,
             "Meta": {"tier": t}} for m, r, a, t in
            [(1, "east", 10, "gold"), (2, "west", 25, "silver"), (3, "east", 40, "gold"), (90, "east", 5, "old")]]
    ingest.upload(rule_id="dcr-" + "0" * 32, stream_name=f"Custom-{table}", logs=logs)

    got = rows(query.query_workspace(WS, f"{table} | where Amount > 5 | project Region, Amount, Tier = Meta.tier "
                                         "| order by Amount desc", timespan=timedelta(hours=1)))
    assert got == [{"Region": "east", "Amount": 40, "Tier": "gold"}, {"Region": "west", "Amount": 25, "Tier": "silver"},
                   {"Region": "east", "Amount": 10, "Tier": "gold"}]
    got = rows(query.query_workspace(WS, f"{table} | summarize Total = sum(Amount), n = count() by Region "
                                         "| sort by Region asc", timespan=(now - timedelta(days=1), now + timedelta(minutes=1))))
    assert got == [{"Region": "east", "Total": 55, "n": 3}, {"Region": "west", "Total": 25, "n": 1}]
    newest = rows(query.query_resource(RES, f"{table} | top 1 by TimeGenerated", timespan=None))[0]
    assert newest["TimeGenerated"] == now - timedelta(minutes=1) and newest["Region"] == "east"

    batch = query.query_batch([
        LogsBatchQuery(WS, f"{table} | count", timespan=None),
        LogsBatchQuery(WS, "NoSuchTable | take 1", timespan=None),
    ])
    assert rows(batch[0]) == [{"Count": 4}]
    assert batch[1].status == LogsQueryStatus.FAILURE and "NoSuchTable" in batch[1].message

    with pytest.raises(HttpResponseError) as e:
        query.query_workspace(WS, f"{table} | where Missing == 1", timespan=None)
    assert e.value.status_code == 400 and "Missing" in str(e.value)
    with pytest.raises(HttpResponseError):
        query.query_workspace(WS, f"{table} | render timechart", timespan=None)

    url, bundle = mcle_https
    ctx = ssl.create_default_context(cafile=bundle)
    auth = {"Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0.", "x-ms-client-request-id": str(uuid.uuid4())}

    def get(path):
        req = urllib.request.Request(url + path, headers=auth)
        return json.load(urllib.request.urlopen(req, context=ctx))

    q = urllib.parse.quote(f"{table} | where Region == 'west' | project Amount")
    assert get(f"/v1/workspaces/{WS}/query?query={q}")["tables"][0]["rows"] == [[25]]
    assert get(f"/v1{RES}/query?query={q}&timespan=PT1H")["tables"][0]["rows"] == [[25]]
    meta = get(f"/v1/workspaces/{WS}/metadata")
    cols = {c["name"]: c["type"] for t in meta["tables"] if t["name"] == table for c in t["columns"]}
    assert cols["TimeGenerated"] == "datetime" and cols["Amount"] == "long" and cols["Meta"] == "dynamic"
    req = urllib.request.Request(url + f"/v1/workspaces/{WS}/metadata", data=b"{}", method="POST",
                                 headers={**auth, "Content-Type": "application/json"})
    assert json.load(urllib.request.urlopen(req, context=ctx))["workspaces"][0]["id"] == WS

    with pytest.raises(HttpResponseError):
        ingest.upload(rule_id="dcr-1", stream_name="NotAStream", logs=logs)


def test_application_insights(clients, mcle, monkeypatch):
    monkeypatch.setenv("APPLICATIONINSIGHTS_STATSBEAT_DISABLED_ALL", "true")
    from azure.monitor.opentelemetry.exporter import AzureMonitorLogExporter, AzureMonitorTraceExporter
    from opentelemetry.sdk._logs import LoggerProvider, LoggingHandler
    from opentelemetry.sdk._logs.export import SimpleLogRecordProcessor
    from opentelemetry.sdk.resources import Resource
    from opentelemetry.sdk.trace import TracerProvider
    from opentelemetry.sdk.trace.export import SimpleSpanProcessor
    from opentelemetry.trace import SpanKind, Status, StatusCode

    _, query = clients
    role = "svc" + uuid.uuid4().hex[:8]
    conn = f"InstrumentationKey=00000000-0000-0000-0000-00000000000a;IngestionEndpoint={mcle}/"
    resource = Resource.create({"service.name": role})
    kw = dict(connection_string=conn, disable_offline_storage=True)

    tracer = TracerProvider(resource=resource)
    tracer.add_span_processor(SimpleSpanProcessor(AzureMonitorTraceExporter(**kw)))
    t = tracer.get_tracer("test")
    with t.start_as_current_span("GET /orders", kind=SpanKind.SERVER,
                                 attributes={"http.request.method": "GET", "http.response.status_code": 200,
                                             "url.full": "http://shop/orders"}):
        with t.start_as_current_span("SELECT orders", kind=SpanKind.CLIENT,
                                     attributes={"db.system": "postgresql", "db.statement": "SELECT 1",
                                                 "server.address": "db"}) as s:
            s.set_status(Status(StatusCode.ERROR))
    tracer.shutdown()

    logs = LoggerProvider(resource=resource)
    logs.add_log_record_processor(SimpleLogRecordProcessor(AzureMonitorLogExporter(**kw)))
    log = logging.getLogger(role)
    log.propagate = False
    log.addHandler(LoggingHandler(logger_provider=logs))
    log.warning("low stock", extra={"sku": "A1"})
    try:
        raise ValueError("bad order")
    except ValueError:
        log.exception("failed")
    logs.shutdown()

    def q(kql):
        return rows(query.query_workspace(WS, kql, timespan=timedelta(hours=1)))

    req = q(f"AppRequests | where AppRoleName == '{role}' | project Name, Success, ResultCode, Url, OperationId")
    assert [(r["Name"], r["Success"], r["ResultCode"], r["Url"]) for r in req] == \
        [("GET /orders", True, "200", "http://shop/orders")]
    dep = q(f"AppDependencies | where AppRoleName == '{role}' | project Name, DependencyType, Success, OperationId, DurationMs")
    assert [(d["Name"], d["DependencyType"], d["Success"]) for d in dep] == [("SELECT orders", "postgresql", False)]
    assert dep[0]["OperationId"] == req[0]["OperationId"] and dep[0]["DurationMs"] >= 0
    traces = q(f"AppTraces | where AppRoleName == '{role}' | project Message, SeverityLevel, Sku = Properties.sku")
    assert traces == [{"Message": "low stock", "SeverityLevel": 2, "Sku": "A1"}]
    ex = q(f"AppExceptions | where AppRoleName == '{role}' | project ExceptionType, OuterMessage")
    # The exporter reports the log message as the exception message.
    assert ex == [{"ExceptionType": "ValueError", "OuterMessage": "failed"}]

    body = json.dumps([{"iKey": "00000000-0000-0000-0000-00000000000a", "time": datetime.now(timezone.utc).isoformat(),
                        "name": "Microsoft.ApplicationInsights.Event", "tags": {"ai.cloud.role": role},
                        "data": {"baseType": "EventData", "baseData": {"ver": 2, "name": "checkout"}}},
                       {"iKey": "not-a-key", "time": "2026-01-01T00:00:00Z", "data": {"baseType": "EventData"}}])
    req = urllib.request.Request(f"{mcle}/v2/track", data=body.encode(), method="POST",
                                 headers={"Content-Type": "application/json"})
    resp = urllib.request.urlopen(req)
    assert resp.status == 206
    got = json.load(resp)
    assert (got["itemsReceived"], got["itemsAccepted"], got["errors"][0]["index"]) == (2, 1, 1)
    assert q(f"AppEvents | where AppRoleName == '{role}' | project Name") == [{"Name": "checkout"}]
