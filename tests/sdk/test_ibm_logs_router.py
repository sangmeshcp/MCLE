"""Logs Routing targets. No approved client library covers v3, so the calls are plain HTTPS."""
import requests

from conftest import start
from test_ibm_cis import ACCOUNT, grant
from test_ibm_iam_resources import bearer, ok

LOGS = "crn:v1:bluemix:public:logs:us-south:a/acc:guid::"
HOST = {"Host": "api.us-south.logs-router.cloud.ibm.com"}


def test_iam_is_enforced():
    server = start()
    url = next(server)
    try:
        admin = bearer(url, "admin-key")

        def caller(name, service, role):
            sid = ok(requests.post(f"{url}/v1/serviceids/", headers=admin, json={
                "account_id": ACCOUNT, "name": name})).json()
            key = ok(requests.post(f"{url}/v1/apikeys", headers=admin, json={
                "name": name, "iam_id": sid["iam_id"], "account_id": ACCOUNT})).json()["apikey"]
            token = bearer(url, key)
            grant(url, admin, sid["iam_id"], service, role)
            return {**token, **HOST}

        stranger = caller("stranger", "kms", "Manager")
        reader = caller("reader", "logs-router", "Reader")
        targets = f"{url}/v3/targets"
        body = {"name": "kept", "destination_crn": LOGS}
        kept = ok(requests.post(targets, headers={**admin, **HOST}, json=body)).json()
        one = f"{targets}/{kept['id']}"
        ok(requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"}))

        for method, path in [("GET", targets), ("POST", targets), ("GET", one), ("PATCH", one), ("DELETE", one)]:
            assert requests.request(method, path, headers=stranger, json=body).status_code == 403, (method, path)
        assert ok(requests.get(one, headers=reader)).json()["name"] == "kept"
        assert [t["id"] for t in ok(requests.get(targets, headers=reader)).json()["targets"]] == [kept["id"]]
        for method, path in [("POST", targets), ("PATCH", one), ("DELETE", one)]:
            assert requests.request(method, path, headers=reader, json=body).status_code == 403, (method, path)
    finally:
        next(server, None)
