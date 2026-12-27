"""Kafka consumer: reads each new blob and writes the order to Table storage and PostgreSQL."""

import json
import os
import sys
from urllib.parse import urlparse

import pg8000.native
from azure.appconfiguration import AzureAppConfigurationClient
from azure.data.tables import TableClient
from azure.identity import DefaultAzureCredential
from azure.keyvault.secrets import SecretClient
from azure.storage.blob import ContainerClient
from kafka import KafkaConsumer
from kafka.admin import KafkaAdminClient, NewTopic
from kafka.errors import TopicAlreadyExistsError

import telemetry

credential = DefaultAzureCredential()
AzureAppConfigurationClient(os.environ["CONFIG_ENDPOINT"], credential).get_configuration_setting("orders:currency")
container = ContainerClient(os.environ["BLOB_URL"], os.environ["CONTAINER"], credential=credential)
table = TableClient(os.environ["TABLE_URL"].rstrip("/"), os.environ["TABLE"], credential=credential)
log, count = telemetry.setup("refapp-worker")

# Only the local runner sets this, when there is no PostgreSQL server to use.
db = None
if os.environ.get("REFAPP_SKIP_DB"):
    print("WARNING: SKIPPING THE RELATIONAL DATABASE STEP (no server)", file=sys.stderr)
else:
    login = json.loads(SecretClient(os.environ["VAULT_URL"], credential).get_secret("db").value)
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
    # An Event Grid BlobCreated event; `data.url` is .../<container>/<blob>.
    url = json.loads(record.value)["data"]["url"]
    name = urlparse(url).path.split("/", 2)[2]
    order = json.loads(container.download_blob(name).readall())
    table.upsert_entity({"PartitionKey": "orders", "RowKey": order["id"], **order})
    if db:
        db.run(
            "INSERT INTO orders VALUES (:id, :item, :amount) ON CONFLICT (id) DO NOTHING",
            id=order["id"],
            item=order["item"],
            amount=order["amount"],
        )
    log.info("stored order %s", order["id"])
    count("orders_stored")
    consumer.commit()
