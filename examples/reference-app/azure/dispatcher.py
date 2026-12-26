"""Stands in for the function's queue trigger: MCLE runs Azure Functions on HTTP triggers only."""

import os
import time

import requests
from azure.identity import DefaultAzureCredential
from azure.storage.queue import QueueClient

queue = QueueClient.from_queue_url(os.environ["QUEUE_URL"], credential=DefaultAzureCredential())

while True:
    for message in queue.receive_messages(visibility_timeout=30):
        reply = requests.post(
            os.environ["FUNCTION_URL"],
            data=message.content,
            headers={"x-functions-key": os.environ["FUNCTION_KEY"]},
            timeout=30,
        )
        # A failed message comes back when its visibility timeout ends, as with the real trigger.
        if reply.ok:
            queue.delete_message(message)
    time.sleep(0.5)
