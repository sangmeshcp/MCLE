"""/_mcle/messages and /_mcle/invocations: what clients sent, read without consuming it."""
import io
import json
import urllib.request
import zipfile
from urllib.parse import urlparse

import boto3
import requests
from azure.eventhub import EventData, EventHubProducerClient
from azure.servicebus import ServiceBusClient, ServiceBusMessage
from kafka import KafkaConsumer, KafkaProducer


def get(mcle, path):
    return json.load(urllib.request.urlopen(f"{mcle}/_mcle/{path}"))


def amqp_connection(mcle):
    port = get(mcle, "info")["ports"]["amqp"]
    return (f"Endpoint=sb://localhost:{port};SharedAccessKeyName=RootManageSharedAccessKey;"
            "SharedAccessKey=mcle;UseDevelopmentEmulator=true")


def test_kafka_records_stay_unconsumed(mcle):
    bootstrap = f"127.0.0.1:{get(mcle, 'info')['ports']['kafka']}"
    p = KafkaProducer(bootstrap_servers=bootstrap)
    p.send("inspected", key=b"k", value=b"v1", headers=[("h", b"1")]).get(timeout=10)
    p.send("inspected", value=b"\xff\x00").get(timeout=10)
    p.close()

    rows = get(mcle, "messages?service=kafka&name=inspected")
    assert [(r["body"], r["body_encoding"], r["offset"]) for r in rows] == [
        ("v1", "utf-8", 0), ("/wA=", "base64", 1)]
    assert rows[0]["cloud"] is None and rows[0]["key"] == "k" and rows[0]["attributes"] == {"h": "1"}

    c = KafkaConsumer("inspected", bootstrap_servers=bootstrap, group_id="after-inspect",
                      auto_offset_reset="earliest", consumer_timeout_ms=3000)
    assert [m.offset for m in c] == [0, 1]
    c.close()


def test_service_bus_messages_are_not_locked_or_counted(mcle):
    with ServiceBusClient.from_connection_string(amqp_connection(mcle)) as client:
        with client.get_queue_sender("inspected") as s:
            s.send_messages(ServiceBusMessage("hello", application_properties={"kind": "test"}))
        (row,) = get(mcle, "messages?cloud=azure&service=servicebus&name=inspected")
        assert (row["body"], row["state"], row["receives"]) == ("hello", "visible", 0)
        assert row["attributes"]["kind"] == "test"
        with client.get_queue_receiver("inspected", max_wait_time=2) as r:
            (got,) = r.receive_messages(max_message_count=5, max_wait_time=5)
            assert got.delivery_count == 0
            r.complete_message(got)
    assert get(mcle, "messages?service=servicebus&name=inspected") == []


def test_event_hub_events(mcle):
    producer = EventHubProducerClient.from_connection_string(amqp_connection(mcle), eventhub_name="inspected-hub")
    with producer:
        producer.send_batch([EventData("e1")], partition_id="0")
    rows = get(mcle, "messages?name=inspected-hub")
    assert [(r["service"], r["body"]) for r in rows] == [("kafka", "e1")]


def test_lambda_invocations(mcle):
    kw = {"endpoint_url": mcle, "region_name": "us-east-1",
          "aws_access_key_id": "test", "aws_secret_access_key": "test"}
    code = io.BytesIO()
    with zipfile.ZipFile(code, "w") as z:
        z.writestr("app.py", "def handler(event, context):\n    raise ValueError(event['why'])\n")
    lam = boto3.client("lambda", **kw)
    lam.create_function(FunctionName="inspected", Runtime="python3.12", Handler="app.handler",
                        Role="arn:aws:iam::000000000000:role/r", Code={"ZipFile": code.getvalue()})
    lam.invoke(FunctionName="inspected", Payload=json.dumps({"why": "boom"}))
    (row,) = get(mcle, "invocations?service=lambda&name=inspected")
    assert row["error"] and "boom" in row["result"] and json.loads(row["payload"]) == {"why": "boom"}
    lam.delete_function(FunctionName="inspected")


# The function reports what it was sent, so the test can tell it got the real values.
ECHO_LAMBDA = """
def handler(event, context):
    h = event["headers"]
    print("auth is", h["authorization"])
    ok = h["authorization"] == "Bearer lambda-secret-token" and h["x-api-key"] == "lambda-secret-key"
    return {"statusCode": 200, "cookies": ["session=lambda-secret-session"],
            "headers": {"Set-Cookie": "id=lambda-secret-cookie", "x-ok": str(ok)},
            "body": h["authorization"]}
"""


def test_function_url_credentials_are_redacted(mcle):
    kw = {"endpoint_url": mcle, "region_name": "us-east-1",
          "aws_access_key_id": "test", "aws_secret_access_key": "test"}
    code = io.BytesIO()
    with zipfile.ZipFile(code, "w") as z:
        z.writestr("app.py", ECHO_LAMBDA)
    lam = boto3.client("lambda", **kw)
    lam.create_function(FunctionName="redacted-url", Runtime="python3.12", Handler="app.handler",
                        Role="arn:aws:iam::000000000000:role/r", Code={"ZipFile": code.getvalue()})
    url = urlparse(lam.create_function_url_config(FunctionName="redacted-url", AuthType="NONE")["FunctionUrl"])
    r = requests.get(f"{mcle}/?X-Amz-Signature=lambda-secret-signature&q=kept",
                     headers={"Host": url.netloc, "Authorization": "Bearer lambda-secret-token",
                              "X-Api-Key": "lambda-secret-key", "Cookie": "c=lambda-secret-jar"})
    # The function and the caller see the originals.
    assert r.headers["x-ok"] == "True" and r.text == "Bearer lambda-secret-token"
    assert "lambda-secret-cookie" in r.headers["Set-Cookie"]
    (row,) = get(mcle, "invocations?name=redacted-url")
    assert "lambda-secret" not in json.dumps(row), row
    event = json.loads(row["payload"])
    assert event["headers"]["authorization"] == "redacted"
    assert event["queryStringParameters"] == {"X-Amz-Signature": "redacted", "q": "kept"}
    assert json.loads(row["result"])["headers"]["Set-Cookie"] == "redacted"
    assert "auth is redacted" in row["logs"]
    lam.delete_function(FunctionName="redacted-url")


AZURE_APP = """
import azure.functions as func

app = func.FunctionApp(http_auth_level=func.AuthLevel.ANONYMOUS)

@app.route(route="who")
def who(req: func.HttpRequest) -> func.HttpResponse:
    return func.HttpResponse(req.headers["x-functions-key"] + " " + req.params["code"],
                             headers={"Set-Cookie": "a=azure-secret-cookie"})
"""


def test_azure_function_credentials_are_redacted(mcle):
    name = "redactedfn"
    site = (f"{mcle}/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg"
            f"/providers/Microsoft.Web/sites/{name}")
    bearer = {"Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."}
    requests.put(f"{site}?api-version=2023-12-01", headers=bearer,
                 json={"location": "eastus", "kind": "functionapp,linux"}).raise_for_status()
    requests.put(f"{site}/config/appsettings?api-version=2023-12-01", headers=bearer,
                 json={"properties": {"FUNCTIONS_WORKER_RUNTIME": "python"}}).raise_for_status()
    package = io.BytesIO()
    with zipfile.ZipFile(package, "w") as z:
        z.writestr("function_app.py", AZURE_APP)
        z.writestr("host.json", '{"version": "2.0"}')
    requests.post(f"{mcle}/api/zipdeploy", headers={"Host": f"{name}.scm.azurewebsites.net"},
                  data=package.getvalue()).raise_for_status()
    r = requests.get(f"{mcle}/api/who?code=azure-secret-code",
                     headers={"Host": f"{name}.azurewebsites.net", "x-functions-key": "azure-secret-key"})
    assert r.text == "azure-secret-key azure-secret-code", r.text
    (row,) = get(mcle, f"invocations?service=functions&name={name}")
    assert "azure-secret" not in json.dumps(row), row
    assert json.loads(row["payload"])["query"] == {"code": "redacted"}
