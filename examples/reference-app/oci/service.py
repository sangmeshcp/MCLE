"""HTTP service: POST /orders stores the order in Object Storage, which raises an event."""

import json
import os
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import cloud

currency = cloud.app_config()["currency"]
token = cloud.secret("TOKEN_SECRET")


class Orders(BaseHTTPRequestHandler):
    def do_POST(self):
        if self.path != "/orders" or self.headers.get("Authorization") != f"Bearer {token}":
            return self.send_error(404 if self.path != "/orders" else 401)
        order = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        order.update(id=str(uuid.uuid4()), currency=currency)
        cloud.objects.put_object(
            os.environ["NAMESPACE"], os.environ["ORDERS_BUCKET"], f"orders/{order['id']}.json", json.dumps(order)
        )
        cloud.log("service", f"accepted order {order['id']}")
        cloud.count("orders_received")
        body = json.dumps({"id": order["id"]}).encode()
        self.send_response(202)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


ThreadingHTTPServer(("127.0.0.1", int(os.environ.get("PORT", "8080"))), Orders).serve_forever()
