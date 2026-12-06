# verifies(L2): ibm/appconfiguration: get_config
import time
import uuid

import requests
from ibm_appconfiguration import AppConfiguration


def test_client_sdk_evaluates_flags_and_properties(mcle):
    guid = str(uuid.uuid4())
    base = f"{mcle}/apprapp/feature/v1/instances/{guid}"
    h = {"Authorization": "Bearer e30.eyJzdWIiOiJ0ZXN0In0."}

    def post(path, body):
        r = requests.post(base + path, json=body, headers=h)
        assert r.status_code == 201, r.text

    post("/collections", {"name": "Web", "collection_id": "web"})
    post("/segments", {"name": "Beta", "segment_id": "beta",
                       "rules": [{"attribute_name": "plan", "operator": "is", "values": ["beta"]}]})
    post("/environments/dev/features", {
        "name": "Dark", "feature_id": "dark", "type": "STRING", "enabled_value": "on", "disabled_value": "off",
        "enabled": True, "collections": [{"collection_id": "web"}],
        "segment_rules": [{"rules": [{"segments": ["beta"]}], "value": "beta-on", "order": 1, "rollout_percentage": 100}],
    })
    post("/environments/dev/properties", {
        "name": "Rps", "property_id": "rps", "type": "NUMERIC", "value": 10, "collections": [{"collection_id": "web"}],
    })
    post("/environments/dev/features", {
        "name": "Other", "feature_id": "other", "type": "BOOLEAN", "enabled_value": True, "disabled_value": False,
    })

    AppConfiguration.set_relay_proxy_endpoint(mcle)
    client = AppConfiguration.get_instance()
    client.init(region="us-south", guid=guid, apikey="relay-key")
    client.set_context(collection_id="web", environment_id="dev")
    deadline = time.time() + 10
    while not client.get_features() and time.time() < deadline:
        time.sleep(0.1)

    assert set(client.get_features()) == {"dark"}
    dark = client.get_feature("dark")
    assert dark.get_current_value("user-1", {"plan": "beta"}) == "beta-on"
    assert dark.get_current_value("user-2", {"plan": "free"}) == "on"
    assert client.get_property("rps").get_current_value("user-1") == 10
