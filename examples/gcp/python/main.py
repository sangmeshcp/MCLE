"""Pub/Sub message -> Cloud Function -> Cloud Storage object, against MCLE.

MCLE serves Google Cloud over REST only, so every client selects the REST transport.

Run: mcle run --strict=L2 -- python main.py
"""

import io
import os
import time
import zipfile

import requests
from google.api_core.client_options import ClientOptions
from google.api_core.exceptions import NotFound
from google.auth.credentials import AnonymousCredentials
from google.cloud import functions_v2, pubsub_v1, storage

FUNCTION = """
import base64

import functions_framework
from google.cloud import storage

@functions_framework.cloud_event
def on_message(event):
    text = base64.b64decode(event.data["message"]["data"]).decode()
    storage.Client().bucket("mcle-results").blob("result.txt").upload_from_string(text.upper())
"""


def main():
    # `mcle run` sets PUBSUB_EMULATOR_HOST, which makes the Pub/Sub client open a gRPC
    # channel even when asked for REST.
    os.environ.pop("PUBSUB_EMULATOR_HOST", None)
    project = os.environ["GOOGLE_CLOUD_PROJECT"]
    rest = dict(transport="rest", credentials=AnonymousCredentials(),
                client_options=ClientOptions(api_endpoint=os.environ["MCLE_ENDPOINT"]))
    publisher = pubsub_v1.PublisherClient(**rest)
    functions = functions_v2.FunctionServiceClient(**rest)
    # The storage client reads STORAGE_EMULATOR_HOST, which `mcle run` sets.
    bucket = storage.Client().create_bucket("mcle-results")

    topic = publisher.create_topic(name=f"projects/{project}/topics/jobs").name
    parent = f"projects/{project}/locations/us-central1"
    upload = functions.generate_upload_url(request={"parent": parent})
    package = io.BytesIO()
    with zipfile.ZipFile(package, "w") as archive:
        archive.writestr("main.py", FUNCTION)
    requests.put(upload.upload_url, data=package.getvalue(),
                 headers={"content-type": "application/zip"}, timeout=30).raise_for_status()
    functions.create_function(parent=parent, function_id="shout", function={
        "build_config": {"runtime": "python312", "entry_point": "on_message",
                         "source": {"storage_source": upload.storage_source}},
        "service_config": {"environment_variables": {"STORAGE_EMULATOR_HOST": os.environ["STORAGE_EMULATOR_HOST"]}},
        "event_trigger": {"pubsub_topic": topic,
                          "event_type": "google.cloud.pubsub.topic.v1.messagePublished"},
    }).result()

    publisher.publish(topic, b"hello").result()

    deadline = time.time() + 30
    while True:
        try:
            result = bucket.blob("result.txt").download_as_bytes()
            break
        except NotFound:
            if time.time() > deadline:
                raise
            time.sleep(0.2)
    assert result == b"HELLO", result
    print("gcp/python: OK")


if __name__ == "__main__":
    main()
