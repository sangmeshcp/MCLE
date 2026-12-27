"""Sends one order and checks where it ended up. Runs with admin credentials."""

import json
import os
import sys
import time
import urllib.request
from datetime import datetime, timedelta, timezone

# `mcle` points the SDKs at emulator hosts without credentials; check as the admin instead.
for variable in list(os.environ):
    if "_EMULATOR_HOST" in variable:
        del os.environ[variable]

import pg8000.native
from google.auth.transport.requests import AuthorizedSession
from google.cloud import logging, secretmanager_v1, storage
from google.cloud.firestore_v1.services.firestore import FirestoreClient
from google.oauth2.credentials import Credentials

out = json.load(open(os.environ["OUTPUTS"]))["check"]["value"]
project = out["project"]
admin = Credentials(os.environ["GOOGLE_OAUTH_ACCESS_TOKEN"])
secrets = secretmanager_v1.SecretManagerServiceClient(credentials=admin, transport="rest")


def secret(name):
    return secrets.access_secret_version(name=name).payload.data.decode()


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

bucket = storage.Client(project=project, credentials=admin).bucket(out["bucket"])
wait_for("object in Cloud Storage", lambda: bucket.blob(f"orders/{order_id}.json").exists())
firestore = FirestoreClient(credentials=admin, transport="rest")
document = f"projects/{project}/databases/(default)/documents/orders/{order_id}"
wait_for("document in Firestore", lambda: firestore.get_document(request={"name": document}))

if os.environ.get("REFAPP_SKIP_DB"):
    print("WARNING: RELATIONAL DATABASE NOT CHECKED (no server)", file=sys.stderr)
else:
    login = json.loads(secret(out["db_secret"]))
    db = pg8000.native.Connection(
        login["username"],
        host=login["host"],
        port=login["port"],
        database=login["dbname"],
        password=login["password"],
    )
    wait_for("row in PostgreSQL", lambda: db.run("SELECT 1 FROM orders WHERE id = :id", id=order_id))

logs = logging.Client(project=project, credentials=admin, _use_grpc=False)
for name in ["refapp-service", "refapp-worker"]:
    query = f'logName="projects/{project}/logs/{name}" AND textPayload:"{order_id}"'
    wait_for(f"log line in {name}", lambda query=query: list(logs.list_entries(filter_=query)))

metrics = AuthorizedSession(admin)
for metric in ["orders_received", "orders_stored"]:

    def series(metric=metric):
        now = datetime.now(timezone.utc)
        reply = metrics.get(
            f"https://monitoring.googleapis.com/v3/projects/{project}/timeSeries",
            params={
                "filter": f'metric.type="custom.googleapis.com/refapp/{metric}"',
                "interval.startTime": (now - timedelta(minutes=10)).isoformat(),
                "interval.endTime": (now + timedelta(minutes=10)).isoformat(),
            },
            timeout=30,
        )
        reply.raise_for_status()
        return reply.json().get("timeSeries")

    wait_for(f"metric {metric}", series)
print(f"PASS: order {order_id} went all the way through")
