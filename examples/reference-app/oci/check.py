"""Sends one order and checks where it ended up. Runs with admin credentials."""

import base64
import json
import os
import sys
import time
import urllib.request
from datetime import datetime, timedelta, timezone

import oci
import pymysql

out = json.load(open(os.environ["OUTPUTS"]))["check"]["value"]
env = out["env"]
config = oci.config.from_file(os.environ["OCI_CONFIG_FILE"])
secrets = oci.secrets.SecretsClient(config)


def secret(name):
    return base64.b64decode(secrets.get_secret_bundle(name).data.secret_bundle_content.content).decode()


def wait_for(what, check, seconds=60):
    deadline = time.time() + seconds
    while True:
        try:
            result = check()
            if result:
                print(f"ok: {what}")
                return result
        except Exception as error:
            if time.time() > deadline:
                raise AssertionError(f"{what}: {error}") from error
        if time.time() > deadline:
            raise AssertionError(f"timed out waiting for {what}")
        time.sleep(0.5)


request = urllib.request.Request(
    f"http://127.0.0.1:{os.environ['PORT']}/orders",
    data=json.dumps({"item": "coffee", "amount": 3}).encode(),
    headers={"Authorization": f"Bearer {secret(out['token_secret'])}"},
)
order_id = wait_for("service accepts the order", lambda: json.load(urllib.request.urlopen(request)))["id"]

objects = oci.object_storage.ObjectStorageClient(config)
wait_for(
    "object in Object Storage",
    lambda: objects.head_object(env["NAMESPACE"], env["ORDERS_BUCKET"], f"orders/{order_id}.json"),
)
nosql = oci.nosql.NosqlClient(config)
wait_for(
    "row in NoSQL",
    lambda: nosql.get_row(out["table"], [f"id:{order_id}"], compartment_id=env["COMPARTMENT"]).data.value,
)

if os.environ.get("REFAPP_SKIP_DB"):
    print("WARNING: RELATIONAL DATABASE NOT CHECKED (no server)", file=sys.stderr)
else:
    login = json.loads(secret(out["db_secret"]))
    db = pymysql.connect(
        host=login["host"],
        port=login["port"],
        user=login["username"],
        password=login["password"],
        database=login["dbname"],
        autocommit=True,
    )

    def row():
        cursor = db.cursor()
        cursor.execute("SELECT 1 FROM orders WHERE id = %s", (order_id,))
        return cursor.fetchone()

    wait_for("row in MySQL", row)

search = oci.loggingsearch.LogSearchClient(config)


def logged(source):
    now = datetime.now(timezone.utc)
    details = oci.loggingsearch.models.SearchLogsDetails(
        time_start=now - timedelta(minutes=10),
        time_end=now + timedelta(minutes=1),
        search_query=f'search "{env["COMPARTMENT"]}" | where source = \'{source}\'',
    )
    found = search.search_logs(details).data.results
    return any(order_id in json.dumps(r.data, default=str) for r in found)


for source in ["service", "worker"]:
    wait_for(f"log line from the {source}", lambda source=source: logged(source))

monitoring = oci.monitoring.MonitoringClient(config)
for metric in ["orders_received", "orders_stored"]:

    def series(metric=metric):
        details = oci.monitoring.models.SummarizeMetricsDataDetails(namespace="refapp", query=f"{metric}[1m].sum()")
        return monitoring.summarize_metrics_data(env["COMPARTMENT"], details).data

    wait_for(f"metric {metric}", series)
# OCI does not delete a bucket that holds objects, and the provider has no option to empty it.
objects.delete_object(env["NAMESPACE"], env["ORDERS_BUCKET"], f"orders/{order_id}.json")
print(f"PASS: order {order_id} went all the way through")
