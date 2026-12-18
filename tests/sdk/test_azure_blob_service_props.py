# verifies(L2): azure/blob: Service_SetProperties, Service_GetProperties
import base64
import json
import urllib.request

import pytest
from azure.core.exceptions import HttpResponseError
from azure.storage.blob import BlobAnalyticsLogging, BlobServiceClient, CorsRule, Metrics, RetentionPolicy, StaticWebsite

SUB = "00000000-0000-0000-0000-000000000000"
KEY = base64.b64encode(b"emulator-account-key").decode()


def _arm(mcle, path, body):
    url = f"{mcle}/subscriptions/{SUB}/resourceGroups/rg-svcprops{path}"
    req = urllib.request.Request(url, data=json.dumps(body).encode(), method="PUT",
                                 headers={"Content-Type": "application/json",
                                          "Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."})
    urllib.request.urlopen(req).read()


def _service(mcle, account):
    _arm(mcle, "?api-version=2021-04-01", {"location": "eastus"})
    _arm(mcle, f"/providers/Microsoft.Storage/storageAccounts/{account}?api-version=2023-05-01",
         {"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}})
    return BlobServiceClient(f"http://{account}.blob.core.windows.net",
                             credential={"account_name": account, "account_key": KEY}, proxies={"http": mcle})


def test_service_properties_round_trip(mcle):
    svc = _service(mcle, "svcprops1")
    got = svc.get_service_properties()
    assert got["analytics_logging"].read is False and got["hour_metrics"].enabled is True
    assert got["cors"] == [] and got["delete_retention_policy"].enabled is False
    assert got["static_website"].enabled is False

    svc.set_service_properties(
        analytics_logging=BlobAnalyticsLogging(read=True, write=True, delete=False,
                                               retention_policy=RetentionPolicy(enabled=True, days=5)),
        hour_metrics=Metrics(enabled=True, include_apis=False, retention_policy=RetentionPolicy(enabled=True, days=3)),
        minute_metrics=Metrics(enabled=True, include_apis=True, retention_policy=RetentionPolicy(enabled=True, days=1)),
        cors=[CorsRule(["https://example.com"], ["GET", "PUT"], allowed_headers=["x-ms-meta-*"],
                       exposed_headers=["x-ms-request-id"], max_age_in_seconds=600)],
        target_version="2021-08-06",
        delete_retention_policy=RetentionPolicy(enabled=True, days=7),
        static_website=StaticWebsite(enabled=True, index_document="index.html", error_document404_path="404.html"),
    )
    got = svc.get_service_properties()
    assert got["analytics_logging"].read and got["analytics_logging"].write and not got["analytics_logging"].delete
    assert got["analytics_logging"].retention_policy.days == 5
    assert got["hour_metrics"].include_apis is False and got["hour_metrics"].retention_policy.days == 3
    assert got["minute_metrics"].enabled and got["minute_metrics"].retention_policy.days == 1
    rule = got["cors"][0]
    assert rule.allowed_origins == "https://example.com" and rule.allowed_methods == "GET,PUT"
    assert rule.max_age_in_seconds == 600 and rule.exposed_headers == "x-ms-request-id"
    assert got["target_version"] == "2021-08-06"
    assert got["delete_retention_policy"].enabled and got["delete_retention_policy"].days == 7
    assert got["static_website"].enabled and got["static_website"].index_document == "index.html"
    assert got["static_website"].error_document404_path == "404.html"


def test_omitted_sections_keep_their_value_and_empty_cors_clears(mcle):
    svc = _service(mcle, "svcprops2")
    svc.set_service_properties(cors=[CorsRule(["*"], ["GET"])], delete_retention_policy=RetentionPolicy(enabled=True, days=2))
    svc.set_service_properties(static_website=StaticWebsite(enabled=True, index_document="i.html"))
    got = svc.get_service_properties()
    assert len(got["cors"]) == 1 and got["delete_retention_policy"].days == 2
    assert got["static_website"].enabled
    svc.set_service_properties(cors=[])
    assert svc.get_service_properties()["cors"] == []
    assert svc.get_service_properties()["delete_retention_policy"].enabled


def test_missing_account_is_not_found(mcle):
    svc = BlobServiceClient("http://nosuchacct.blob.core.windows.net",
                            credential={"account_name": "nosuchacct", "account_key": KEY}, proxies={"http": mcle})
    with pytest.raises(HttpResponseError):
        svc.get_service_properties()
    with pytest.raises(HttpResponseError):
        svc.set_service_properties(delete_retention_policy=RetentionPolicy(enabled=True, days=1))
