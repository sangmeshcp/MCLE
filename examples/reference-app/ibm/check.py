"""Sends one order and checks where it ended up. Runs with admin credentials."""

import json
import os
import sys
import time
import urllib.request

import ibm_boto3
import pg8000.native
import requests
from ibm_botocore.client import Config
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_secrets_manager_sdk.secrets_manager_v2 import SecretsManagerV2
from ibmcloudant.cloudant_v1 import CloudantV1

out = json.load(open(os.environ["OUTPUTS"]))["check"]["value"]
env = out["env"]
region = env["REGION"]
authenticator = IAMAuthenticator(os.environ["IBMCLOUD_API_KEY"])
secrets = SecretsManagerV2(authenticator=authenticator)
secrets.set_service_url(f"https://{env['SECRETS_GUID']}.{region}.secrets-manager.appdomain.cloud")


def secret(name):
    return secrets.get_secret(id=name).get_result()["payload"]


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

objects = ibm_boto3.client(
    "s3",
    ibm_api_key_id=os.environ["IBMCLOUD_API_KEY"],
    ibm_service_instance_id=env["COS_INSTANCE"],
    ibm_auth_endpoint="https://iam.cloud.ibm.com/identity/token",
    config=Config(signature_version="oauth"),
    endpoint_url=f"https://s3.{region}.cloud-object-storage.appdomain.cloud",
)
key = f"orders/{order_id}.json"
wait_for("object in Object Storage", lambda: objects.head_object(Bucket=env["ORDERS_BUCKET"], Key=key))

documents = CloudantV1(authenticator=authenticator)
documents.set_service_url(out["cloudant_url"])
wait_for("document in Cloudant", lambda: documents.get_document(db=out["table"], doc_id=order_id).get_result())

if os.environ.get("REFAPP_SKIP_DB"):
    print("WARNING: RELATIONAL DATABASE NOT CHECKED (no server)", file=sys.stderr)
else:
    postgres = json.loads(secret(out["db_secret"]))["connection"]["postgres"]
    db = pg8000.native.Connection(
        postgres["authentication"]["username"],
        password=postgres["authentication"]["password"],
        host=postgres["hosts"][0]["hostname"],
        port=postgres["hosts"][0]["port"],
        database=postgres["path"].strip("/"),
    )
    wait_for("row in PostgreSQL", lambda: db.run("SELECT 1 FROM orders WHERE id = :id", id=order_id))


def bearer():
    return {"Authorization": f"Bearer {authenticator.token_manager.get_token()}"}


def logged(source):
    reply = requests.post(
        f"https://{env['LOGS_GUID']}.api.{region}.logs.cloud.ibm.com/v1/query",
        headers={**bearer(), "Accept": "text/event-stream"},
        json={"query": f"source logs | filter $l.subsystemname == '{source}'", "metadata": {"syntax": "dataprime"}},
        timeout=20,
    )
    reply.raise_for_status()
    return order_id in reply.text


def series(metric):
    reply = requests.get(
        f"https://{region}.monitoring.cloud.ibm.com/prometheus/api/v1/query",
        headers=bearer(),
        params={"query": metric},
        timeout=20,
    )
    reply.raise_for_status()
    return reply.json()["data"]["result"]


if os.environ.get("REFAPP_SKIP_TELEMETRY"):
    print("WARNING: LOGS AND METRICS NOT CHECKED IN THIS RUN", file=sys.stderr)
else:
    for source in ["service", "worker"]:
        wait_for(f"log line from the {source}", lambda source=source: logged(source))
    for metric in ["orders_received", "orders_stored"]:
        wait_for(f"metric {metric}", lambda metric=metric: series(metric))
# COS does not delete a bucket that holds objects.
objects.delete_object(Bucket=env["ORDERS_BUCKET"], Key=key)
print(f"PASS: order {order_id} went all the way through")
