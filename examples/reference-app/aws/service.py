"""HTTP service: POST /orders stores the order in S3. S3 then notifies the queue."""

import json
import os
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import boto3

ssm = boto3.client("ssm")
secrets = boto3.client("secretsmanager")
s3 = boto3.client("s3")
logs = boto3.client("logs")
cloudwatch = boto3.client("cloudwatch")

config = json.loads(ssm.get_parameter(Name=os.environ["CONFIG_PARAM"])["Parameter"]["Value"])
token = secrets.get_secret_value(SecretId=os.environ["TOKEN_SECRET"])["SecretString"]

stream = f"{os.getpid()}-{int(time.time())}"
logs.create_log_stream(logGroupName=os.environ["LOG_GROUP"], logStreamName=stream)


def log(message):
    logs.put_log_events(
        logGroupName=os.environ["LOG_GROUP"],
        logStreamName=stream,
        logEvents=[{"timestamp": int(time.time() * 1000), "message": message}],
    )


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        if self.path != "/orders" or self.headers["Authorization"] != f"Bearer {token}":
            return self.reply(401, {"error": "unauthorized"})
        order = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        order_id = str(uuid.uuid4())
        order.update(id=order_id, currency=config["currency"])
        s3.put_object(Bucket=os.environ["BUCKET"], Key=f"orders/{order_id}.json", Body=json.dumps(order))
        log(f"accepted order {order_id}")
        cloudwatch.put_metric_data(
            Namespace=config["metric_namespace"],
            MetricData=[{"MetricName": "OrdersReceived", "Value": 1}],
        )
        self.reply(202, {"id": order_id})

    def reply(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


ThreadingHTTPServer(("127.0.0.1", int(os.environ["PORT"])), Handler).serve_forever()
