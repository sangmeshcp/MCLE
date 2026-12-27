"""Function on the Pub/Sub topic: forwards each Cloud Storage notification to Kafka."""

import base64
import os

import functions_framework
from kafka import KafkaProducer

producer = KafkaProducer(bootstrap_servers=os.environ["KAFKA_BOOTSTRAP"].split(","))


@functions_framework.cloud_event
def consume(event):
    # The notification's data is the object's metadata (JSON_API_V1).
    metadata = base64.b64decode(event.data["message"]["data"])
    producer.send(os.environ["TOPIC"], metadata).get(timeout=20)
