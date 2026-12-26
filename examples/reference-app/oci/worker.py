"""Kafka consumer: reads each new object and writes the order to NoSQL and MySQL."""

import json
import os
import sys

import oci
import pymysql
from kafka import KafkaConsumer
from kafka.admin import KafkaAdminClient, NewTopic
from kafka.errors import TopicAlreadyExistsError

import cloud

nosql = oci.nosql.NosqlClient(cloud.config)
cloud.app_config()

# Only the local runner sets this, when there is no MySQL server to use.
db = None
if os.environ.get("REFAPP_SKIP_DB"):
    print("WARNING: SKIPPING THE RELATIONAL DATABASE STEP (no server)", file=sys.stderr)
else:
    login = json.loads(cloud.secret("DB_SECRET"))
    db = pymysql.connect(
        host=login["host"],
        port=login["port"],
        user=login["username"],
        password=login["password"],
        database=login["dbname"],
        autocommit=True,
    )
    db.cursor().execute("CREATE TABLE IF NOT EXISTS orders (id varchar(64) PRIMARY KEY, item text, amount int)")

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
    event = json.loads(record.value)["data"]
    found = cloud.objects.get_object(
        os.environ["NAMESPACE"], event["additionalDetails"]["bucketName"], event["resourceName"]
    )
    order = json.loads(found.data.content)
    row = oci.nosql.models.UpdateRowDetails(value=order, compartment_id=os.environ["COMPARTMENT"])
    nosql.update_row(os.environ["TABLE"], row)
    if db:
        db.cursor().execute(
            "INSERT IGNORE INTO orders VALUES (%s, %s, %s)", (order["id"], order["item"], order["amount"])
        )
    cloud.log("worker", f"stored order {order['id']}")
    cloud.count("orders_stored")
    consumer.commit()
