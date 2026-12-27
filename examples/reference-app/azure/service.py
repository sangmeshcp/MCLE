"""HTTP service: POST /orders stores the order as a blob, which raises an Event Grid event."""

import json
import os
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from azure.appconfiguration import AzureAppConfigurationClient
from azure.identity import DefaultAzureCredential
from azure.keyvault.secrets import SecretClient
from azure.storage.blob import ContainerClient

import telemetry

credential = DefaultAzureCredential()
config = AzureAppConfigurationClient(os.environ["CONFIG_ENDPOINT"], credential)
currency = config.get_configuration_setting("orders:currency").value
token = SecretClient(os.environ["VAULT_URL"], credential).get_secret("api-token").value
container = ContainerClient(os.environ["BLOB_URL"], os.environ["CONTAINER"], credential=credential)
log, count = telemetry.setup("refapp-service")


class Orders(BaseHTTPRequestHandler):
    def do_POST(self):
        if self.path != "/orders" or self.headers.get("Authorization") != f"Bearer {token}":
            return self.send_error(404 if self.path != "/orders" else 401)
        order = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        order.update(id=str(uuid.uuid4()), currency=currency)
        container.upload_blob(f"orders/{order['id']}.json", json.dumps(order))
        log.info("accepted order %s", order["id"])
        count("orders_received")
        body = json.dumps({"id": order["id"]}).encode()
        self.send_response(202)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


ThreadingHTTPServer(("127.0.0.1", int(os.environ.get("PORT", "8080"))), Orders).serve_forever()
