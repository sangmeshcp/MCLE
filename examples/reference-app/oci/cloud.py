"""What the service and the worker share: clients, config, secrets and telemetry."""

import base64
import json
import os
from datetime import datetime, timezone

import oci

config = oci.config.from_file(os.environ["OCI_CONFIG_FILE"])
region = os.environ["REGION"]
objects = oci.object_storage.ObjectStorageClient(config)
_secrets = oci.secrets.SecretsClient(config)
_logs = oci.loggingingestion.LoggingClient(config)
_metrics = oci.monitoring.MonitoringClient(
    config, service_endpoint=f"https://telemetry-ingestion.{region}.oraclecloud.com"
)


def secret(name):
    bundle = _secrets.get_secret_bundle(os.environ[name]).data
    return base64.b64decode(bundle.secret_bundle_content.content).decode()


def app_config():
    found = objects.get_object(os.environ["NAMESPACE"], os.environ["CONFIG_BUCKET"], "config.json")
    return json.loads(found.data.content)


def log(source, text):
    models = oci.loggingingestion.models
    now = datetime.now(timezone.utc)
    entry = models.LogEntry(id=f"{source}-{now.timestamp()}", data=text, time=now)
    batch = models.LogEntryBatch(source=source, type="refapp", entries=[entry])
    _logs.put_logs(os.environ["LOG_ID"], models.PutLogsDetails(specversion="1.0", log_entry_batches=[batch]))


def count(metric):
    models = oci.monitoring.models
    data = models.MetricDataDetails(
        namespace="refapp",
        compartment_id=os.environ["COMPARTMENT"],
        name=metric,
        dimensions={"app": "refapp"},
        datapoints=[models.Datapoint(timestamp=datetime.now(timezone.utc), value=1)],
    )
    reply = _metrics.post_metric_data(models.PostMetricDataDetails(metric_data=[data])).data
    if reply.failed_metrics_count:
        raise RuntimeError(f"metric refused: {reply.failed_metrics[0].message}")
