"""Kafka consumer: reads each new object and writes the order to Firestore and PostgreSQL."""

import json
import os
import sys
from datetime import datetime, timezone

import pg8000.native
import google.auth
from google.auth.transport.requests import AuthorizedSession
from google.cloud import logging, parametermanager_v1, secretmanager_v1, storage
from google.cloud.firestore_v1.services.firestore import FirestoreClient
from google.cloud.firestore_v1.types import Document, Value
from kafka import KafkaConsumer
from kafka.admin import KafkaAdminClient, NewTopic
from kafka.errors import TopicAlreadyExistsError

project = os.environ["PROJECT"]
parameters = parametermanager_v1.ParameterManagerClient(transport="rest")
secrets = secretmanager_v1.SecretManagerServiceClient(transport="rest")
objects = storage.Client(project=project)
firestore = FirestoreClient(transport="rest")
log = logging.Client(project=project, _use_grpc=False).logger("refapp-worker")
metrics = AuthorizedSession(google.auth.default(["https://www.googleapis.com/auth/cloud-platform"])[0])

json.loads(parameters.get_parameter_version(name=os.environ["CONFIG"]).payload.data)

# Only the local runner sets this, when there is no PostgreSQL server to use.
db = None
if os.environ.get("REFAPP_SKIP_DB"):
    print("WARNING: SKIPPING THE RELATIONAL DATABASE STEP (no server)", file=sys.stderr)
else:
    login = json.loads(secrets.access_secret_version(name=os.environ["DB_SECRET"]).payload.data)
    db = pg8000.native.Connection(
        login["username"],
        host=login["host"],
        port=login["port"],
        database=login["dbname"],
        password=login["password"],
    )
    db.run("CREATE TABLE IF NOT EXISTS orders (id text PRIMARY KEY, item text, amount int)")


# Cloud Monitoring's Python client is gRPC only, which MCLE does not serve: use its REST API.
def count(metric):
    now = datetime.now(timezone.utc).isoformat()
    series = {
        "metric": {"type": f"custom.googleapis.com/refapp/{metric}"},
        "resource": {"type": "global"},
        "points": [{"interval": {"endTime": now}, "value": {"int64Value": "1"}}],
    }
    url = f"https://monitoring.googleapis.com/v3/projects/{project}/timeSeries"
    metrics.post(url, json={"timeSeries": [series]}, timeout=30).raise_for_status()


brokers = os.environ["KAFKA_BOOTSTRAP"].split(",")
try:
    KafkaAdminClient(bootstrap_servers=brokers).create_topics([NewTopic(os.environ["TOPIC"], 1, 1)])
except TopicAlreadyExistsError:
    pass

consumer = KafkaConsumer(
    os.environ["TOPIC"],
    bootstrap_servers=brokers,
    group_id="orders-worker",
    auto_offset_reset="earliest",
    enable_auto_commit=False,
)
for record in consumer:
    notification = json.loads(record.value)
    blob = objects.bucket(notification["bucket"]).blob(notification["name"])
    order = json.loads(blob.download_as_bytes())
    fields = {
        "item": Value(string_value=order["item"]),
        "amount": Value(integer_value=order["amount"]),
        "currency": Value(string_value=order["currency"]),
    }
    name = f"projects/{project}/databases/(default)/documents/orders/{order['id']}"
    firestore.update_document(document=Document(name=name, fields=fields))
    if db:
        db.run(
            "INSERT INTO orders VALUES (:id, :item, :amount) ON CONFLICT (id) DO NOTHING",
            id=order["id"],
            item=order["item"],
            amount=order["amount"],
        )
    log.log_text(f"stored order {order['id']}")
    count("orders_stored")
    consumer.commit()
