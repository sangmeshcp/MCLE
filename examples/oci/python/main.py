"""Queue message -> OCI Function -> object, against MCLE.

MCLE does not pull or run container images. It runs a function whose image is a `data:` URL
holding Python source; that form exists only in MCLE, and real OCI needs a container image.

Run: mcle run --strict=L2 -- python main.py
"""

import base64
import json
import os
import tempfile

import oci
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

SOURCE = """
def handler(event, context):
    return {"result": event["text"].upper()}
"""


def config(directory):
    # OCI clients sign every request. MCLE reads the signature without checking it.
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = os.path.join(directory, "key.pem")
    with open(key_file, "wb") as f:
        f.write(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                  serialization.NoEncryption()))
    return {"tenancy": os.environ["OCI_TENANCY"], "user": "ocid1.user.oc1..mcle",
            "fingerprint": "00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00",
            "key_file": key_file, "region": os.environ["OCI_REGION"]}


def main():
    with tempfile.TemporaryDirectory() as directory:
        run(config(directory))


def run(cfg):
    at = {"service_endpoint": os.environ["OCI_SERVICE_ENDPOINT"]}
    compartment = cfg["tenancy"]
    objects = oci.object_storage.ObjectStorageClient(cfg, **at)
    queue_admin = oci.queue.QueueAdminClient(cfg, **at)
    queues = oci.queue.QueueClient(cfg, **at)
    management = oci.functions.FunctionsManagementClient(cfg, **at)
    invoker = oci.functions.FunctionsInvokeClient(cfg, **at)

    namespace = objects.get_namespace().data
    objects.create_bucket(namespace, oci.object_storage.models.CreateBucketDetails(
        name="results", compartment_id=compartment))

    created = queue_admin.create_queue(oci.queue.models.CreateQueueDetails(
        display_name="jobs", compartment_id=compartment))
    work = queue_admin.get_work_request(created.headers["opc-work-request-id"]).data
    queue = work.resources[0].identifier

    app = management.create_application(oci.functions.models.CreateApplicationDetails(
        compartment_id=compartment, display_name="demo", subnet_ids=[])).data
    image = "data:text/x-python;base64," + base64.b64encode(SOURCE.encode()).decode()
    models = oci.functions.models
    # Newer SDKs take the image as typed source details.
    if hasattr(models, "CreateContainerImageFunctionSourceDetails"):
        source = {"source_details": models.CreateContainerImageFunctionSourceDetails(image=image)}
    else:
        source = {"image": image}
    function = management.create_function(models.CreateFunctionDetails(
        application_id=app.id, display_name="shout", memory_in_mbs=128, **source)).data

    queues.put_messages(queue, oci.queue.models.PutMessagesDetails(
        messages=[oci.queue.models.PutMessagesDetailsEntry(content="hello")]))
    for message in queues.get_messages(queue, timeout_in_seconds=0).data.messages:
        response = invoker.invoke_function(
            function.id, invoke_function_body=json.dumps({"text": message.content}).encode())
        objects.put_object(namespace, "results", "result.txt", json.loads(response.data.text)["result"])
        queues.delete_message(queue, message.receipt)

    result = objects.get_object(namespace, "results", "result.txt").data.content
    assert result == b"HELLO", result
    print("oci/python: OK")


if __name__ == "__main__":
    main()
