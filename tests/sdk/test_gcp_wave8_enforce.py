"""Under `enforce`, the control planes added in wave 8 refuse a caller without a role."""
import base64
import json
import pathlib
import uuid

import httplib2
import pytest
import requests
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

from conftest import start

SPECS = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api"


@pytest.fixture(scope="module")
def enforced():
    yield from start({"MCLE_IAM": "enforce"})


def test_allow_and_deny(enforced):
    project = "p" + uuid.uuid4().hex[:8]
    part = lambda v: base64.urlsafe_b64encode(json.dumps(v).encode()).decode().rstrip("=")
    email = f"admin@{project}.iam.gserviceaccount.com"
    bearer = {"authorization": f"Bearer {part({'alg': 'RS256'})}.{part({'email': email})}.c2ln"}
    requests.post(f"{enforced}/v1/projects/{project}:setIamPolicy", timeout=30, json={"policy": {"bindings": [
        {"role": "roles/owner", "members": [f"serviceAccount:{email}"]}]}}).raise_for_status()

    def api(name, path=""):
        doc = (SPECS / name).read_text()
        return build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": f"{enforced}/{path}"})

    calls = [
        api("compute.v1.json", "compute/v1/").healthChecks().list(project=project),
        api("compute.v1.json", "compute/v1/").snapshots().list(project=project),
        api("monitoring.v3.json").projects().uptimeCheckConfigs().list(parent=f"projects/{project}"),
        api("firestore.v1.json").projects().databases().list(parent=f"projects/{project}"),
        api("apikeys.v2.json").projects().locations().keys().list(parent=f"projects/{project}/locations/global"),
    ]
    for call in calls:
        with pytest.raises(HttpError) as e:
            call.execute()
        assert e.value.resp.status == 403, call.uri
        call.headers.update(bearer)
        call.execute()
