"""Lambda on the SQS queue: reads each new object and produces it to Kafka."""

import json
import os
from urllib.parse import unquote_plus

import boto3
from kafka import KafkaProducer

s3 = boto3.client("s3")
producer = KafkaProducer(bootstrap_servers=os.environ["KAFKA_BOOTSTRAP"].split(","))


def handler(event, context):
    for message in event["Records"]:
        # S3 also sends an `s3:TestEvent` without records when the notification is set.
        for record in json.loads(message["body"]).get("Records", []):
            bucket = record["s3"]["bucket"]["name"]
            key = unquote_plus(record["s3"]["object"]["key"])
            order = s3.get_object(Bucket=bucket, Key=key)["Body"].read()
            producer.send(os.environ["TOPIC"], order).get(timeout=20)
            print(f"produced {key}")
