# verifies(L2): ibm/eventnotifications: send_notifications, create_destination, create_subscription
"""A webhook destination whose URL is a Code Engine function's invokes that function."""
import base64
import time

from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_code_engine_sdk.code_engine_v2 import CodeEngineV2

from test_ibm_event_notifications import en, hook, note  # noqa: F401

SOURCE = """
import json
import urllib.request


def main(params):
    urllib.request.urlopen("{url}/from-function", json.dumps(params["data"]).encode(), timeout=5)
    return {{}}
"""


def test_webhook_to_a_function_url_invokes_it(mcle, en, hook):
    c, guid = en
    url, seen = hook
    engine = CodeEngineV2(authenticator=IAMAuthenticator("any-api-key", url=mcle))
    engine.set_service_url(f"{mcle}/v2")
    engine.set_default_headers({"Host": "api.us-south.codeengine.cloud.ibm.com"})
    project = engine.create_project(name="en-fn").get_result()["id"]
    source = base64.b64encode(SOURCE.format(url=url).encode()).decode()
    function = engine.create_function(
        project_id=project, name="consume", runtime="python-3.11",
        code_reference="data:text/plain;base64," + source,
    ).get_result()

    src = c.create_sources(guid, name="app", description="d", enabled=True).get_result()["id"]
    topic = c.create_topic(guid, name="t", sources=[{"id": src, "rules": [{"enabled": True}]}]).get_result()["id"]
    destination = c.create_destination(guid, name="fn", type="webhook", config={"params": {
        "url": function["endpoint"], "verb": "post"}}).get_result()["id"]
    c.create_subscription(guid, name="s", topic_id=topic, destination_id=destination)
    c.send_notifications(guid, body=note(src, "order", id="o1"))

    deadline = time.time() + 30
    while not seen and time.time() < deadline:
        time.sleep(0.1)
    assert seen and seen[0][0] == "/from-function" and seen[0][2] == {"id": "o1"}
