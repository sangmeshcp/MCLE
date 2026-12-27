"""Kafka consumer: writes each order to DynamoDB and PostgreSQL."""

import json
import os
import sys
import time

import boto3
import pg8000.native
from kafka import KafkaConsumer
from kafka.admin import KafkaAdminClient, NewTopic
from kafka.errors import TopicAlreadyExistsError

ssm = boto3.client("ssm")
secrets = boto3.client("secretsmanager")
dynamodb = boto3.resource("dynamodb")
logs = boto3.client("logs")
cloudwatch = boto3.client("cloudwatch")

config = json.loads(ssm.get_parameter(Name=os.environ["CONFIG_PARAM"])["Parameter"]["Value"])
table = dynamodb.Table(os.environ["TABLE"])

stream = f"{os.getpid()}-{int(time.time())}"
logs.create_log_stream(logGroupName=os.environ["LOG_GROUP"], logStreamName=stream)


def log(message):
    logs.put_log_events(
        logGroupName=os.environ["LOG_GROUP"],
        logStreamName=stream,
        logEvents=[{"timestamp": int(time.time() * 1000), "message": message}],
    )


# Only the local runner sets this, when there is no PostgreSQL server to use.
db = None
if os.environ.get("REFAPP_SKIP_DB"):
    print("WARNING: SKIPPING THE RELATIONAL DATABASE STEP (no server)", file=sys.stderr)
else:
    login = json.loads(secrets.get_secret_value(SecretId=os.environ["DB_SECRET"])["SecretString"])
    db = pg8000.native.Connection(
        login["username"],
        host=login["host"],
        port=login["port"],
        database=login["dbname"],
        password=login["password"],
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
    order = json.loads(record.value)
    table.put_item(Item=order)
    if db:
        db.run(
            "INSERT INTO orders VALUES (:id, :item, :amount) ON CONFLICT (id) DO NOTHING",
            id=order["id"],
            item=order["item"],
            amount=order["amount"],
        )
    log(f"stored order {order['id']}")
    cloudwatch.put_metric_data(
        Namespace=config["metric_namespace"],
        MetricData=[{"MetricName": "OrdersStored", "Value": 1}],
    )
    consumer.commit()
