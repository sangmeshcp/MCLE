"""Function behind the topic: forwards each notification to the stream."""

import json
import os

from kafka import KafkaProducer


def main(params):
    producer = KafkaProducer(bootstrap_servers=os.environ["KAFKA_BOOTSTRAP"].split(","))
    producer.send(os.environ["TOPIC"], json.dumps(params["data"]).encode()).get(timeout=20)
    producer.close()
    return {"statusCode": 200}
