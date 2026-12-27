# verifies(L2): oci/identity: CreatePolicy
"""`use` covers writing logs, metrics and NoSQL rows, and policies can name the log group and the
table, as the OCI policy reference says."""
import datetime

import oci
import pytest
import requests
from oci.exceptions import ServiceError

from test_oci_functions import _oci_clients

APP = "refapp"

TENANCY = "ocid1.tenancy.oc1..t"
USER = "ocid1.user.oc1..u"


def test_use_verbs_and_target_variables(mcle, tmp_path):
    _oci_clients(mcle, tmp_path)
    config = {"region": "us-ashburn-1", "tenancy": TENANCY, "user": USER,
              "fingerprint": "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99", "key_file": str(tmp_path / "key.pem")}
    at = dict(service_endpoint=mcle)
    logging = oci.logging.LoggingManagementClient(config, **at)
    group_models = oci.logging.models
    logging.create_log_group(group_models.CreateLogGroupDetails(compartment_id=TENANCY, display_name="g"))
    group = logging.list_log_groups(TENANCY).data[0]
    logging.create_log(group.id, group_models.CreateLogDetails(display_name="l", log_type="CUSTOM"))
    log = logging.list_logs(group.id).data[0]

    nosql = oci.nosql.NosqlClient(config, **at)
    for name in ["orders", "other"]:
        nosql.create_table(oci.nosql.models.CreateTableDetails(
            compartment_id=TENANCY, name=name,
            ddl_statement=f"CREATE TABLE {name} (id STRING, PRIMARY KEY (id))",
            table_limits=oci.nosql.models.TableLimits(max_read_units=1, max_write_units=1, max_storage_in_g_bs=1)))

    identity = oci.identity.IdentityClient(config, **at)
    child = identity.create_compartment(oci.identity.models.CreateCompartmentDetails(
        compartment_id=TENANCY, name=APP, description=APP)).data.id
    statements = [
        f"Allow any-user to use log-content in tenancy where target.loggroup.id = '{group.id}'",
        "Allow any-user to use nosql-rows in tenancy where target.nosql-table.name = 'orders'",
        f"Allow any-user to use metrics in compartment {APP}",
    ]
    identity.create_policy(oci.identity.models.CreatePolicyDetails(
        compartment_id=TENANCY, name="p", description="p", statements=statements))
    requests.post(f"{mcle}/_mcle/iam/mode", json={"mode": "enforce"}).raise_for_status()
    try:
        now = datetime.datetime.now(datetime.timezone.utc)
        ingestion = oci.loggingingestion.LoggingClient(config, **at)
        entry = oci.loggingingestion.models.LogEntry(id="1", data="hello", time=now)
        batch = oci.loggingingestion.models.LogEntryBatch(source="s", type="t", entries=[entry])
        ingestion.put_logs(log.id, oci.loggingingestion.models.PutLogsDetails(
            specversion="1.0", log_entry_batches=[batch]))

        row = oci.nosql.models.UpdateRowDetails(value={"id": "1"}, compartment_id=TENANCY)
        nosql.update_row("orders", row)
        with pytest.raises(ServiceError) as denied:
            nosql.update_row("other", row)
        assert denied.value.status == 404

        monitoring = oci.monitoring.MonitoringClient(config, **at)
        metric = oci.monitoring.models.MetricDataDetails(
            namespace="refapp", compartment_id=child, name="m", dimensions={"a": "b"},
            datapoints=[oci.monitoring.models.Datapoint(timestamp=now, value=1)])
        sent = monitoring.post_metric_data(oci.monitoring.models.PostMetricDataDetails(metric_data=[metric]))
        assert sent.data.failed_metrics_count == 0
        elsewhere = oci.monitoring.models.MetricDataDetails(
            namespace="refapp", compartment_id=TENANCY, name="m", dimensions={"a": "b"},
            datapoints=metric.datapoints)
        with pytest.raises(ServiceError):
            monitoring.post_metric_data(oci.monitoring.models.PostMetricDataDetails(metric_data=[metric, elsewhere]))
    finally:
        requests.post(f"{mcle}/_mcle/iam/mode", json={"mode": "audit"})
