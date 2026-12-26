"""Kafka consumer: reads each new object and writes the order to Cloudant and PostgreSQL."""

import json
import os
import sys

import pg8000.native
from ibmcloudant.cloudant_v1 import CloudantV1, Document
from kafka import KafkaConsumer
from kafka.admin import KafkaAdminClient, NewTopic
from kafka.errors import TopicAlreadyExistsError

import cloud

documents = CloudantV1(authenticator=cloud.authenticator)
documents.set_service_url(os.environ["CLOUDANT_URL"])
cloud.app_config()

# Only the local runner sets this, when there is no PostgreSQL server to use.
db = None
if os.environ.get("REFAPP_SKIP_DB"):
    print("WARNING: SKIPPING THE RELATIONAL DATABASE STEP (no server)", file=sys.stderr)
else:
    postgres = json.loads(cloud.secret("DB_SECRET"))["connection"]["postgres"]
    db = pg8000.native.Connection(
        postgres["authentication"]["username"],
        password=postgres["authentication"]["password"],
        host=postgres["hosts"][0]["hostname"],
        port=postgres["hosts"][0]["port"],
        database=postgres["path"].strip("/"),
    )
    db.run("CREATE TABLE IF NOT EXISTS orders (id text PRIMARY KEY, item text, amount int)")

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
    event = json.loads(record.value)
    found = cloud.objects.get_object(Bucket=event["bucket"], Key=event["key"])
    order = json.loads(found["Body"].read())
    documents.put_document(db=os.environ["TABLE"], doc_id=order["id"], document=Document.from_dict(order))
    if db:
        db.run(
            "INSERT INTO orders VALUES (:id, :item, :amount) ON CONFLICT DO NOTHING",
            id=order["id"], item=order["item"], amount=order["amount"],
        )
    cloud.log("worker", f"stored order {order['id']}")
    cloud.count("orders_stored")
    consumer.commit()
