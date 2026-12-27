"""What the service and the worker share: clients, config, secrets and telemetry."""

import json
import os
import struct
import sys
import time

import ibm_boto3
import requests
from ibm_botocore.client import Config
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_secrets_manager_sdk.secrets_manager_v2 import SecretsManagerV2

region = os.environ["REGION"]
apikey = os.environ["IBMCLOUD_API_KEY"]
authenticator = IAMAuthenticator(apikey)
objects = ibm_boto3.client(
    "s3",
    ibm_api_key_id=apikey,
    ibm_service_instance_id=os.environ["COS_INSTANCE"],
    ibm_auth_endpoint="https://iam.cloud.ibm.com/identity/token",
    config=Config(signature_version="oauth"),
    endpoint_url=f"https://s3.{region}.cloud-object-storage.appdomain.cloud",
)
_secrets = SecretsManagerV2(authenticator=authenticator)
_secrets.set_service_url(f"https://{os.environ['SECRETS_GUID']}.{region}.secrets-manager.appdomain.cloud")


def secret(name):
    return _secrets.get_secret(id=os.environ[name]).get_result()["payload"]


def app_config():
    found = objects.get_object(Bucket=os.environ["CONFIG_BUCKET"], Key="config.json")
    return json.loads(found["Body"].read())


def _post(url, **request):
    headers = {"Authorization": f"Bearer {authenticator.token_manager.get_token()}", **request.pop("headers", {})}
    requests.post(url, headers=headers, timeout=20, **request).raise_for_status()


# Only the runner sets this, for its --strict=L2 run.
telemetry = not os.environ.get("REFAPP_SKIP_TELEMETRY")
if not telemetry:
    print("WARNING: NOT SENDING LOGS AND METRICS IN THIS RUN", file=sys.stderr)


def log(source, text):
    if not telemetry:
        return
    # The Cloud Logs ingestion API.
    entry = {"applicationName": "refapp", "subsystemName": source, "severity": 3,
             "text": text, "timestamp": time.time() * 1000}
    _post(f"https://{os.environ['LOGS_GUID']}.ingress.{region}.logs.cloud.ibm.com/logs/v1/singles", json=[entry])


def _varint(n):
    out = bytearray()
    while n > 0x7F:
        out.append(n & 0x7F | 0x80)
        n >>= 7
    out.append(n)
    return bytes(out)


def _field(number, data):
    return _varint(number << 3 | 2) + _varint(len(data)) + data


def count(metric):
    """One sample by Prometheus remote write: a protobuf in a snappy block of literals."""
    if not telemetry:
        return
    labels = {"__name__": metric, "app": "refapp"}
    series = b"".join(_field(1, _field(1, k.encode()) + _field(2, v.encode())) for k, v in sorted(labels.items()))
    series += _field(2, b"\x09" + struct.pack("<d", 1) + b"\x10" + _varint(int(time.time() * 1000)))
    message = _field(1, series)
    chunks = [message[i:i + 60] for i in range(0, len(message), 60)]
    body = _varint(len(message)) + b"".join(bytes([(len(c) - 1) << 2]) + c for c in chunks)
    _post(f"https://ingest.prws.{region}.monitoring.cloud.ibm.com/prometheus/remote/write", data=body,
          headers={"Content-Type": "application/x-protobuf", "Content-Encoding": "snappy",
                   "X-Prometheus-Remote-Write-Version": "0.1.0"})
