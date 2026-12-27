# verifies(L2): gcp/parametermanager: projects.locations.parameters.create, projects.locations.parameters.versions.create
"""Query parameters by their proto names, as the Terraform provider sends them."""
import base64

import requests


def test_proto_query_names(mcle):
    base = f"{mcle}/v1/projects/proto-names/locations/global/parameters"
    host = {"Host": "parametermanager.googleapis.com"}
    made = requests.post(f"{base}?parameter_id=config", json={}, headers=host)
    assert made.status_code == 200, made.text
    version = requests.post(f"{base}/config/versions?parameter_version_id=v1", headers=host,
                            json={"payload": {"data": base64.b64encode(b"x").decode()}})
    assert version.status_code == 200, version.text
    assert version.json()["name"].endswith("/parameters/config/versions/v1")
