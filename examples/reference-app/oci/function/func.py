"""Function behind the topic: forwards each Object Storage event to the stream."""

import json
import os

from kafka import KafkaProducer


def handler(event, context):
    producer = KafkaProducer(bootstrap_servers=os.environ["KAFKA_BOOTSTRAP"].split(","))
    producer.send(os.environ["TOPIC"], json.dumps(event).encode()).get(timeout=20)
    producer.close()
    return {}
