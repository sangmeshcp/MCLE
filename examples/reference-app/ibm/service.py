"""HTTP service: POST /orders stores the order in Object Storage and publishes its event."""

import json
import os
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from ibm_eventnotifications.event_notifications_v1 import EventNotificationsV1

import cloud

currency = cloud.app_config()["currency"]
token = cloud.secret("TOKEN_SECRET")
events = EventNotificationsV1(authenticator=cloud.authenticator)
events.set_service_url(f"https://{cloud.region}.event-notifications.cloud.ibm.com/event-notifications")


class Orders(BaseHTTPRequestHandler):
    def do_POST(self):
        if self.path != "/orders" or self.headers.get("Authorization") != f"Bearer {token}":
            return self.send_error(404 if self.path != "/orders" else 401)
        order = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        order.update(id=str(uuid.uuid4()), currency=currency)
        bucket, key = os.environ["ORDERS_BUCKET"], f"orders/{order['id']}.json"
        cloud.objects.put_object(Bucket=bucket, Key=key, Body=json.dumps(order))
        # Object Storage events reach Code Engine only by a subscription MCLE lacks, so the
        # service publishes the event itself.
        events.send_notifications(
            instance_id=os.environ["EVENTS_GUID"],
            body={
                "specversion": "1.0",
                "id": order["id"],
                "source": "refapp/orders",
                "type": "refapp.order.created",
                "ibmensourceid": os.environ["EVENT_SOURCE"],
                "data": {"bucket": bucket, "key": key},
            },
        )
        cloud.log("service", f"accepted order {order['id']}")
        cloud.count("orders_received")
        body = json.dumps({"id": order["id"]}).encode()
        self.send_response(202)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


ThreadingHTTPServer(("127.0.0.1", int(os.environ.get("PORT", "8080"))), Orders).serve_forever()
