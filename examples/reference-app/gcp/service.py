"""HTTP service: POST /orders stores the order in Cloud Storage, which notifies the topic."""

import json
import os
import uuid
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import google.auth
from google.auth.transport.requests import AuthorizedSession
from google.cloud import logging, parametermanager_v1, secretmanager_v1, storage

project = os.environ["PROJECT"]
parameters = parametermanager_v1.ParameterManagerClient(transport="rest")
secrets = secretmanager_v1.SecretManagerServiceClient(transport="rest")
bucket = storage.Client(project=project).bucket(os.environ["BUCKET"])
log = logging.Client(project=project, _use_grpc=False).logger("refapp-service")
metrics = AuthorizedSession(google.auth.default(["https://www.googleapis.com/auth/cloud-platform"])[0])

config = json.loads(parameters.get_parameter_version(name=os.environ["CONFIG"]).payload.data)
token = secrets.access_secret_version(name=os.environ["TOKEN_SECRET"]).payload.data.decode()


# Cloud Monitoring's Python client is gRPC only and takes no endpoint variable: use its REST API.
def count(metric):
    now = datetime.now(timezone.utc).isoformat()
    series = {
        "metric": {"type": f"custom.googleapis.com/refapp/{metric}"},
        "resource": {"type": "global"},
        "points": [{"interval": {"endTime": now}, "value": {"int64Value": "1"}}],
    }
    url = f"https://monitoring.googleapis.com/v3/projects/{project}/timeSeries"
    metrics.post(url, json={"timeSeries": [series]}, timeout=30).raise_for_status()


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        if self.path != "/orders" or self.headers["Authorization"] != f"Bearer {token}":
            return self.reply(401, {"error": "unauthorized"})
        order = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        order_id = str(uuid.uuid4())
        order.update(id=order_id, currency=config["currency"])
        bucket.blob(f"orders/{order_id}.json").upload_from_string(json.dumps(order), if_generation_match=0)
        log.log_text(f"accepted order {order_id}")
        count("orders_received")
        self.reply(202, {"id": order_id})

    def reply(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


ThreadingHTTPServer(("127.0.0.1", int(os.environ["PORT"])), Handler).serve_forever()
