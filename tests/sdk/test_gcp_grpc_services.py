# Logging, Monitoring, Trace, KMS, Tasks and Datastore with the clients' default gRPC transport
# (RFC 0008).
# verifies(L2): gcp/logging: entries.write, entries.list, projects.logs.list, projects.logs.delete
# verifies(L2): gcp/logging: projects.sinks.create, projects.sinks.get, projects.sinks.list, projects.sinks.update, projects.sinks.delete
# verifies(L2): gcp/logging: projects.metrics.create, projects.metrics.get, projects.metrics.update, projects.metrics.delete
# verifies(L2): gcp/monitoring: projects.metricDescriptors.create, projects.metricDescriptors.list, projects.timeSeries.create, projects.timeSeries.list
# verifies(L2): gcp/monitoring: projects.alertPolicies.create, projects.alertPolicies.list, projects.notificationChannels.create
# verifies(L2): gcp/cloudtrace: projects.traces.batchWrite
# verifies(L2): gcp/cloudtracev1: projects.traces.get, projects.traces.list, projects.patchTraces
# verifies(L2): gcp/cloudkms: projects.locations.keyRings.create, projects.locations.keyRings.cryptoKeys.create, projects.locations.keyRings.cryptoKeys.encrypt, projects.locations.keyRings.cryptoKeys.decrypt
# verifies(L2): gcp/cloudtasks: projects.locations.queues.create, projects.locations.queues.pause, projects.locations.queues.tasks.create, projects.locations.queues.tasks.list, projects.locations.queues.tasks.delete
# verifies(L2): gcp/datastore: projects.commit, projects.lookup, projects.runQuery, projects.runAggregationQuery, projects.allocateIds, projects.beginTransaction, projects.rollback
import datetime
import uuid

import grpc
import pytest
from google.api_core import exceptions as ex


def channel(url):
    return grpc.insecure_channel(url.split("://")[1])


@pytest.fixture
def project():
    return f"g-{uuid.uuid4().hex[:8]}"


def test_logging(mcle, project):
    from google.cloud.logging_v2.services.config_service_v2 import ConfigServiceV2Client
    from google.cloud.logging_v2.services.config_service_v2.transports import ConfigServiceV2GrpcTransport
    from google.cloud.logging_v2.services.logging_service_v2 import LoggingServiceV2Client
    from google.cloud.logging_v2.services.logging_service_v2.transports import LoggingServiceV2GrpcTransport
    from google.cloud.logging_v2.services.metrics_service_v2 import MetricsServiceV2Client
    from google.cloud.logging_v2.services.metrics_service_v2.transports import MetricsServiceV2GrpcTransport
    from google.cloud.logging_v2.types import LogEntry, LogMetric, LogSink

    c = channel(mcle)
    logs = LoggingServiceV2Client(transport=LoggingServiceV2GrpcTransport(channel=c))
    parent = f"projects/{project}"
    name = f"{parent}/logs/app"
    logs.write_log_entries(log_name=name, resource={"type": "global"},
                           entries=[LogEntry(text_payload="boom", severity="ERROR"),
                                    LogEntry(json_payload={"n": 1})])
    found = list(logs.list_log_entries(resource_names=[parent], filter="severity>=ERROR"))
    assert [e.text_payload for e in found] == ["boom"] and found[0].severity == 500
    assert name in list(logs.list_logs(parent=parent))
    logs.delete_log(log_name=name)
    assert not list(logs.list_log_entries(resource_names=[parent]))

    config = ConfigServiceV2Client(transport=ConfigServiceV2GrpcTransport(channel=c))
    sink = config.create_sink(parent=parent, sink=LogSink(name="s", destination="storage.googleapis.com/b"))
    path = f"{parent}/sinks/s"
    assert sink.name == "s" and config.get_sink(sink_name=path).destination == sink.destination
    config.update_sink(sink_name=path, sink=LogSink(name="s", destination=sink.destination, filter="severity>=ERROR"),
                       update_mask={"paths": ["filter"]})
    assert [s.filter for s in config.list_sinks(parent=parent)] == ["severity>=ERROR"]
    config.delete_sink(sink_name=path)
    with pytest.raises(ex.NotFound):
        config.get_sink(sink_name=path)

    metrics = MetricsServiceV2Client(transport=MetricsServiceV2GrpcTransport(channel=c))
    metrics.create_log_metric(parent=parent, metric=LogMetric(name="m", filter="severity>=ERROR"))
    path = f"{parent}/metrics/m"
    metrics.update_log_metric(metric_name=path, metric=LogMetric(name="m", filter="severity>=INFO"))
    assert metrics.get_log_metric(metric_name=path).filter == "severity>=INFO"
    metrics.delete_log_metric(metric_name=path)


def test_monitoring(mcle, project):
    from google.cloud import monitoring_v3 as m
    from google.cloud.monitoring_v3.services.alert_policy_service.transports import AlertPolicyServiceGrpcTransport
    from google.cloud.monitoring_v3.services.metric_service.transports import MetricServiceGrpcTransport
    from google.cloud.monitoring_v3.services.notification_channel_service.transports import (
        NotificationChannelServiceGrpcTransport)

    c = channel(mcle)
    parent = f"projects/{project}"
    metrics = m.MetricServiceClient(transport=MetricServiceGrpcTransport(channel=c))
    kind = "custom.googleapis.com/n"
    metrics.create_metric_descriptor(name=parent, metric_descriptor={
        "type": kind, "metric_kind": "GAUGE", "value_type": "INT64"})
    assert kind in [d.type for d in metrics.list_metric_descriptors(name=parent)]
    now = datetime.datetime.now(datetime.timezone.utc)
    metrics.create_time_series(name=parent, time_series=[{
        "metric": {"type": kind}, "resource": {"type": "global"},
        "points": [{"interval": {"end_time": now}, "value": {"int64_value": 4}}]}])
    hour = datetime.timedelta(hours=1)
    series = list(metrics.list_time_series(name=parent, filter=f'metric.type="{kind}"',
                                           interval={"start_time": now - hour, "end_time": now + hour},
                                           view=m.ListTimeSeriesRequest.TimeSeriesView.FULL))
    assert series[0].points[0].value.int64_value == 4

    channels = m.NotificationChannelServiceClient(transport=NotificationChannelServiceGrpcTransport(channel=c))
    note = channels.create_notification_channel(name=parent, notification_channel={
        "type": "email", "labels": {"email_address": "a@example.com"}})
    alerts = m.AlertPolicyServiceClient(transport=AlertPolicyServiceGrpcTransport(channel=c))
    policy = alerts.create_alert_policy(name=parent, alert_policy={
        "display_name": "high", "combiner": "OR", "notification_channels": [note.name],
        "conditions": [{"display_name": "c", "condition_threshold": {
            "filter": f'metric.type="{kind}"', "comparison": "COMPARISON_GT", "threshold_value": 1,
            "duration": {"seconds": 60}}}]})
    assert [p.name for p in alerts.list_alert_policies(name=parent)] == [policy.name]


def test_trace(mcle, project):
    from google.cloud import trace_v1, trace_v2
    from google.cloud.trace_v1.services.trace_service.transports import TraceServiceGrpcTransport as V1
    from google.cloud.trace_v2.services.trace_service.transports import TraceServiceGrpcTransport as V2

    c = channel(mcle)
    now = datetime.datetime.now(datetime.timezone.utc)
    trace_id, span_id = uuid.uuid4().hex, "b7ad6b7169203331"
    v2 = trace_v2.TraceServiceClient(transport=V2(channel=c))
    v2.batch_write_spans(name=f"projects/{project}", spans=[{
        "name": f"projects/{project}/traces/{trace_id}/spans/{span_id}", "span_id": span_id,
        "display_name": {"value": "op"}, "start_time": now, "end_time": now}])
    v1 = trace_v1.TraceServiceClient(transport=V1(channel=c))
    assert [s.name for s in v1.get_trace(project_id=project, trace_id=trace_id).spans] == ["op"]
    v1.patch_traces(project_id=project, traces={"traces": [{"project_id": project, "trace_id": uuid.uuid4().hex,
                    "spans": [{"span_id": 7, "name": "v1", "start_time": now, "end_time": now}]}]})
    assert len(list(v1.list_traces(project_id=project))) == 2


def test_kms(mcle, project):
    from google.cloud import kms_v1
    from google.cloud.kms_v1.services.key_management_service.transports import KeyManagementServiceGrpcTransport

    kms = kms_v1.KeyManagementServiceClient(transport=KeyManagementServiceGrpcTransport(channel=channel(mcle)))
    location = f"projects/{project}/locations/global"
    ring = kms.create_key_ring(parent=location, key_ring_id="r", key_ring={})
    key = kms.create_crypto_key(parent=ring.name, crypto_key_id="k", crypto_key={"purpose": "ENCRYPT_DECRYPT"})
    sealed = kms.encrypt(request={"name": key.name, "plaintext": b"secret", "additional_authenticated_data": b"a"})
    opened = kms.decrypt(request={"name": key.name, "ciphertext": sealed.ciphertext,
                                  "additional_authenticated_data": b"a"})
    assert opened.plaintext == b"secret"
    with pytest.raises(ex.InvalidArgument):
        kms.decrypt(name=key.name, ciphertext=sealed.ciphertext)
    assert [k.name for k in kms.list_crypto_keys(parent=ring.name)] == [key.name]
    assert kms.get_iam_policy(request={"resource": key.name}).bindings == []


def test_tasks(mcle, project):
    from google.cloud import tasks_v2
    from google.cloud.tasks_v2.services.cloud_tasks.transports import CloudTasksGrpcTransport

    tasks = tasks_v2.CloudTasksClient(transport=CloudTasksGrpcTransport(channel=channel(mcle)))
    location = f"projects/{project}/locations/us-central1"
    queue = tasks.create_queue(parent=location, queue={"name": f"{location}/queues/q"})
    assert tasks.pause_queue(name=queue.name).state == tasks_v2.Queue.State.PAUSED
    task = tasks.create_task(parent=queue.name, task={"http_request": {
        "url": "http://127.0.0.1:1/x", "http_method": "POST", "body": b"hi"}})
    listed = list(tasks.list_tasks(request={"parent": queue.name, "response_view": "FULL"}))
    assert [t.name for t in listed] == [task.name] and listed[0].http_request.body == b"hi"
    tasks.delete_task(name=task.name)
    assert not list(tasks.list_tasks(parent=queue.name))


def test_datastore(mcle, project, monkeypatch):
    from google.cloud import datastore
    from google.cloud.datastore.query import PropertyFilter

    monkeypatch.setenv("DATASTORE_EMULATOR_HOST", mcle.split("://")[1])
    ds = datastore.Client(project=project)
    assert ds._use_grpc
    key = ds.key("User", "ada")
    entity = datastore.Entity(key)
    entity.update({"age": 36, "tags": ["a"]})
    ds.put(entity)
    assert ds.get(key)["age"] == 36
    other = datastore.Entity(ds.key("User"))
    other.update({"age": 20})
    ds.put(other)
    assert other.key.id
    query = ds.query(kind="User")
    query.add_filter(filter=PropertyFilter("age", ">", 25))
    assert [e.key.name for e in query.fetch()] == ["ada"]
    assert list(ds.aggregation_query(ds.query(kind="User")).count().fetch())[0][0].value == 2
    assert len(ds.allocate_ids(ds.key("User"), 2)) == 2
    with ds.transaction():
        found = ds.get(key)
        found["age"] += 1
        ds.put(found)
    assert ds.get(key)["age"] == 37
    ds.delete(key)
    assert ds.get(key) is None
    with pytest.raises(RuntimeError), ds.transaction():
        ds.put(entity)
        raise RuntimeError("abandon")
    assert ds.get(key) is None
