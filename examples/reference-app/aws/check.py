"""Sends one order and checks where it ended up. Runs with admin credentials."""

import json
import os
import sys
import time
import urllib.request
from datetime import datetime, timedelta, timezone

import boto3
import pg8000.native

out = json.load(open(os.environ["OUTPUTS"]))["check"]["value"]


def client(service):
    return boto3.client(service, region_name=out["region"])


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


token = client("secretsmanager").get_secret_value(SecretId=out["token_secret"])["SecretString"]
request = urllib.request.Request(
    f"http://127.0.0.1:{os.environ['PORT']}/orders",
    data=json.dumps({"item": "coffee", "amount": 3}).encode(),
    headers={"Authorization": f"Bearer {token}"},
)
order_id = wait_for("service accepts the order", lambda: json.load(urllib.request.urlopen(request)))["id"]

wait_for("object in S3", lambda: client("s3").head_object(Bucket=out["bucket"], Key=f"orders/{order_id}.json"))
wait_for(
    "item in DynamoDB",
    lambda: client("dynamodb").get_item(TableName=out["table"], Key={"id": {"S": order_id}}).get("Item"),
)

if os.environ.get("REFAPP_SKIP_DB"):
    print("WARNING: RELATIONAL DATABASE NOT CHECKED (no server)", file=sys.stderr)
else:
    secret = client("secretsmanager").get_secret_value(SecretId=out["db_secret"])["SecretString"]
    login = json.loads(secret)
    db = pg8000.native.Connection(
        login["username"],
        host=login["host"],
        port=login["port"],
        database=login["dbname"],
        password=login["password"],
    )
    wait_for("row in PostgreSQL", lambda: db.run("SELECT 1 FROM orders WHERE id = :id", id=order_id))

for group in out["log_groups"]:
    wait_for(
        f"log line in {group}",
        lambda group=group: client("logs").filter_log_events(
            logGroupName=group, filterPattern=f'"{order_id}"'
        )["events"],
    )

now = datetime.now(timezone.utc)
for metric in ["OrdersReceived", "OrdersStored"]:
    wait_for(
        f"metric {metric}",
        lambda metric=metric: client("cloudwatch").get_metric_statistics(
            Namespace=out["namespace"],
            MetricName=metric,
            StartTime=now - timedelta(minutes=10),
            EndTime=now + timedelta(minutes=10),
            Period=60,
            Statistics=["Sum"],
        )["Datapoints"],
    )
print(f"PASS: order {order_id} went all the way through")
