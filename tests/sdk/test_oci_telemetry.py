# verifies(L2): oci/monitoring: PostMetricData, SummarizeMetricsData, ListMetrics, ListAlarmsStatus, GetAlarmHistory
# verifies(L2): oci/loggingingestion: PutLogs
# verifies(L2): oci/loggingsearch: SearchLogs
"""Custom metrics with MQL queries and alarms, and custom logs pushed and searched."""
import json
import threading
import time
import uuid
from datetime import datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, HTTPServer

import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
M = oci.monitoring.models


@pytest.fixture
def cfg(mcle, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    c = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
         "fingerprint": FINGERPRINT, "key_file": str(key_file)}
    signer = oci.signer.Signer(c["tenancy"], c["user"], FINGERPRINT, str(key_file))
    return c, {"signer": signer, "service_endpoint": mcle}


@pytest.fixture
def comp():
    return "ocid1.compartment.oc1.." + uuid.uuid4().hex[:12]


def test_metrics_and_alarms(cfg, comp):
    c, kw = cfg
    mon = oci.monitoring.MonitoringClient(c, **kw)
    now = datetime.now(timezone.utc)

    # [10m] queries bucket on a 10-minute grid; keep the first batch clear of a bucket boundary.
    into_bucket = (now.minute % 10) * 60 + now.second
    anchor = now - timedelta(seconds=120) if into_bucket < 120 else now

    def md(name, host, values, ns="app_metrics", at=None):
        at = at or now
        return M.MetricDataDetails(namespace=ns, compartment_id=comp, name=name, dimensions={"host": host},
                                   metadata={"unit": "ms"}, datapoints=[
                                       M.Datapoint(timestamp=at - timedelta(seconds=s), value=v) for s, v in values])

    r = mon.post_metric_data(M.PostMetricDataDetails(metric_data=[
        md("Latency", "web1", [(50, 100.0), (40, 300.0)], at=anchor), md("Latency", "web2", [(30, 50.0)], at=anchor),
        md("Latency", "web1", [(20, 1.0)], ns="oci_compute", at=anchor),
    ])).data
    assert r.failed_metrics_count == 1 and "oci_" in r.failed_metrics[0].message

    start, end = now - timedelta(minutes=10), now + timedelta(minutes=1)

    def summarize(q):
        return mon.summarize_metrics_data(comp, M.SummarizeMetricsDataDetails(
            namespace="app_metrics", query=q, start_time=start, end_time=end)).data

    per_host = {s.dimensions["host"]: [p.value for p in s.aggregated_datapoints]
                for s in summarize("Latency[10m].max()")}
    assert per_host == {"web1": [300.0], "web2": [50.0]}
    grouped = summarize("Latency[10m].grouping().mean()")
    assert [p.value for p in grouped[0].aggregated_datapoints] == [150.0] and grouped[0].dimensions == {}
    assert [s.dimensions["host"] for s in summarize('Latency[10m]{host = "web*"}.max() > 100')] == ["web1"]
    assert summarize('Latency[10m]{host != "web1"}.count()')[0].aggregated_datapoints[0].value == 1
    with pytest.raises(oci.exceptions.ServiceError) as e:
        summarize("Latency.max()")
    assert e.value.status == 400

    listed = mon.list_metrics(comp, M.ListMetricsDetails(namespace="app_metrics")).data
    assert sorted(m.dimensions["host"] for m in listed) == ["web1", "web2"]

    seen = []

    class Hook(BaseHTTPRequestHandler):
        def do_POST(self):
            seen.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
            self.send_response(200)
            self.end_headers()

        def log_message(self, *a):
            pass

    srv = HTTPServer(("127.0.0.1", 0), Hook)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    ons_cp = oci.ons.NotificationControlPlaneClient(c, **kw)
    ons_dp = oci.ons.NotificationDataPlaneClient(c, **kw)
    topic = ons_cp.create_topic(oci.ons.models.CreateTopicDetails(name="t" + uuid.uuid4().hex[:6],
                                                                  compartment_id=comp)).data.topic_id
    ons_dp.create_subscription(oci.ons.models.CreateSubscriptionDetails(
        topic_id=topic, compartment_id=comp, protocol="CUSTOM_HTTPS", endpoint=f"http://127.0.0.1:{srv.server_port}/"))

    alarm = mon.create_alarm(M.CreateAlarmDetails(
        display_name="slow", compartment_id=comp, metric_compartment_id=comp, namespace="app_metrics",
        query="Latency[1m].max() > 500", severity="CRITICAL", destinations=[topic], is_enabled=True)).data
    status = mon.list_alarms_status(comp).data
    assert [(s.display_name, s.status) for s in status] == [("slow", "OK")]

    mon.post_metric_data(M.PostMetricDataDetails(metric_data=[md("Latency", "web2", [(1, 900.0)])]))
    status = mon.list_alarms_status(comp, status="FIRING").data
    assert [s.id for s in status] == [alarm.id] and status[0].timestamp_triggered
    end_wait = time.time() + 5
    while not seen and time.time() < end_wait:
        time.sleep(0.05)
    srv.shutdown()
    assert seen and seen[0]["type"] == "OK_TO_FIRING" and seen[0]["severity"] == "CRITICAL"

    history = mon.get_alarm_history(alarm.id).data
    assert [e.summary for e in history.entries] == ["State transitioned from OK to FIRING"]

    mon.update_alarm(alarm.id, M.UpdateAlarmDetails(suppression=M.Suppression(
        time_suppress_from=now - timedelta(minutes=1), time_suppress_until=now + timedelta(hours=1))))
    assert mon.list_alarms_status(comp).data[0].status == "SUSPENDED"


def test_logs(cfg, comp):
    c, kw = cfg
    mgmt = oci.logging.LoggingManagementClient(c, **kw)
    lg = mgmt.create_log_group(oci.logging.models.CreateLogGroupDetails(
        compartment_id=comp, display_name="app")).headers
    group = [g for g in mgmt.list_log_groups(comp).data if g.display_name == "app"][0]
    mgmt.create_log(group.id, oci.logging.models.CreateLogDetails(display_name="api", log_type="CUSTOM"))
    log = [l for l in mgmt.list_logs(group.id).data if l.display_name == "api"][0]
    assert lg

    ingest = oci.loggingingestion.LoggingClient(c, **kw)
    LI = oci.loggingingestion.models
    now = datetime.now(timezone.utc)
    entries = [LI.LogEntry(data=json.dumps({"level": lvl, "ms": ms}), id=str(uuid.uuid4()),
                           time=now - timedelta(seconds=s)) for s, lvl, ms in
               [(30, "INFO", 20), (20, "ERROR", 500), (10, "ERROR", 90)]]
    entries.append(LI.LogEntry(data="plain text line", id=str(uuid.uuid4()), time=now))
    ingest.put_logs(log.id, LI.PutLogsDetails(specversion="1.0", log_entry_batches=[LI.LogEntryBatch(
        entries=entries, source="api-1", type="app.access", defaultlogentrytime=now)]))
    with pytest.raises(oci.exceptions.ServiceError) as e:
        ingest.put_logs("ocid1.log.oc1..missing", LI.PutLogsDetails(specversion="1.0", log_entry_batches=[
            LI.LogEntryBatch(entries=entries, source="s", type="t", defaultlogentrytime=now)]))
    assert e.value.status == 404

    search = oci.loggingsearch.LogSearchClient(c, **kw)
    LS = oci.loggingsearch.models

    def run(q, **extra):
        return search.search_logs(LS.SearchLogsDetails(time_start=now - timedelta(minutes=5),
                                                       time_end=now + timedelta(minutes=1), search_query=q), **extra).data

    got = run(f'search "{comp}/{group.id}/{log.id}" | where data.level = \'error\' | sort by datetime desc')
    assert [r.data["logContent"]["data"]["ms"] for r in got.results] == [90, 500]
    assert got.summary.result_count == 2
    first = got.results[0].data["logContent"]
    assert first["source"] == "api-1" and first["type"] == "app.access" and first["oracle"]["logid"] == log.id
    got = run(f'search "{comp}" | where data.message = \'*text*\'')
    assert [r.data["logContent"]["data"]["message"] for r in got.results] == ["plain text line"]
    got = run(f'search "{comp}/{group.id}" | where data.ms > 50 and not data.level = \'INFO\' | limit 1')
    assert len(got.results) == 1
    page = search.search_logs(LS.SearchLogsDetails(time_start=now - timedelta(minutes=5), time_end=now + timedelta(minutes=1),
                                                   search_query=f'search "{comp}"'), limit=3)
    assert len(page.data.results) == 3 and page.headers["opc-next-page"] == "3"
    with pytest.raises(oci.exceptions.ServiceError) as e:
        run(f'search "{comp}" | stats count')
    assert e.value.status == 400
