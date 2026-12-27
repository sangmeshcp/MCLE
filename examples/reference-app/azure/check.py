"""Sends one order and checks where it ended up. Runs with admin credentials."""

import json
import os
import sys
import time
import urllib.request
from datetime import timedelta

import pg8000.native
from azure.data.tables import TableClient
from azure.core.credentials import AzureNamedKeyCredential
from azure.identity import ClientSecretCredential
from azure.keyvault.secrets import SecretClient
from azure.monitor.query import LogsQueryClient
from azure.storage.blob import ContainerClient

out = json.load(open(os.environ["OUTPUTS"]))["check"]["value"]
admin = ClientSecretCredential(
    os.environ["AZURE_TENANT_ID"],
    os.environ["AZURE_CLIENT_ID"],
    os.environ["AZURE_CLIENT_SECRET"],
    authority=os.environ["AZURE_AUTHORITY_HOST"],
    disable_instance_discovery=True,
)
secrets = SecretClient(out["vault_url"], admin)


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
    headers={"Authorization": f"Bearer {secrets.get_secret('api-token').value}"},
)
order_id = wait_for("service accepts the order", lambda: json.load(urllib.request.urlopen(request)))["id"]

# Blobs and entities are read with the account key: Owner is a management role only.
key = AzureNamedKeyCredential(out["account"], out["account_key"])
container = ContainerClient(out["blob_url"], "orders", credential=out["account_key"])
wait_for("blob in Blob Storage", lambda: container.get_blob_client(f"orders/{order_id}.json").exists())
table = TableClient(out["table_url"].rstrip("/"), "orders", credential=key)
wait_for("entity in Table storage", lambda: table.get_entity("orders", order_id))

if os.environ.get("REFAPP_SKIP_DB"):
    print("WARNING: RELATIONAL DATABASE NOT CHECKED (no server)", file=sys.stderr)
else:
    login = json.loads(secrets.get_secret("db").value)
    db = pg8000.native.Connection(
        login["username"],
        host=login["host"],
        port=login["port"],
        database=login["dbname"],
        password=login["password"],
    )
    wait_for("row in PostgreSQL", lambda: db.run("SELECT 1 FROM orders WHERE id = :id", id=order_id))

logs = LogsQueryClient(admin)


def rows(query):
    result = logs.query_workspace(out["workspace_id"], query, timespan=timedelta(minutes=10))
    return [row for table in result.tables for row in table.rows]


for role in ["service", "worker"]:
    text = "accepted" if role == "service" else "stored"
    query = f'AppTraces | where Message == "{text} order {order_id}"'
    wait_for(f"log line in Application Insights from the {role}", lambda query=query: rows(query))
for metric in ["orders_received", "orders_stored"]:
    query = f'AppMetrics | where Name == "{metric}"'
    wait_for(f"metric {metric}", lambda query=query: rows(query))
print(f"PASS: order {order_id} went all the way through")
