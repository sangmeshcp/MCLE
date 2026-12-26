"""Forwards a Blob Storage event, taken off the queue, to the stream."""

import os

import azure.functions as func
from kafka import KafkaProducer

app = func.FunctionApp(http_auth_level=func.AuthLevel.FUNCTION)
producer = KafkaProducer(bootstrap_servers=os.environ["KAFKA_BOOTSTRAP"].split(","))


@app.route(route="consume", methods=["POST"])
def consume(req: func.HttpRequest) -> func.HttpResponse:
    producer.send(os.environ["TOPIC"], req.get_body()).get(timeout=20)
    return func.HttpResponse(status_code=204)
