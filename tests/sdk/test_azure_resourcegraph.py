# verifies(L2): azure/resourcegraph: Resources
# verifies(L1): azure/resourcegraph: McleCheckReadResource, McleCheckReadGroup, McleCheckReadSubscription
"""Resource Graph queries over what the ARM services hold. The SDK package
azure-mgmt-resourcegraph is not among the test requirements, so this speaks REST."""
import uuid

import pytest
import requests
from azure.mgmt.authorization import AuthorizationManagementClient

from azure_iam import Enforced, holder, https  # noqa: F401
from test_azure_arm_resources import SUB

PATH = "/providers/Microsoft.ResourceGraph/resources?api-version=2022-10-01"
AUTH = {"Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."}


@pytest.fixture
def estate(mcle):
    run = uuid.uuid4().hex[:8]
    group = f"RG-Graph-{run}"
    base = f"{mcle}/subscriptions/{SUB}/resourceGroups/{group}"

    def put(url, body):
        r = requests.put(url, json=body, headers=AUTH)
        assert r.status_code in (200, 201), r.text

    put(f"{base}?api-version=2021-04-01", {"location": "eastus", "tags": {"run": run}})
    for i, (location, tags) in enumerate([("East US", {"env": "prod"}), ("eastus", {}), ("westus", {"env": "dev"})]):
        put(f"{base}/providers/Microsoft.Network/virtualNetworks/vnet{i}?api-version=2023-09-01",
            {"location": location, "tags": tags,
             "properties": {"addressSpace": {"addressPrefixes": [f"10.{i}.0.0/16"]}}})
    put(f"{base}/providers/Microsoft.Example/widgets/w1?api-version=2020-01-01",
        {"location": "eastus", "properties": {"size": 3, "adminPassword": "hunter2"}})
    put(f"{base}/providers/Microsoft.Network/dnsZones/g{run}.test?api-version=2018-05-01", {"location": "global"})
    return mcle, run, group.lower()


def query(url, q, status=200, **body):
    r = requests.post(url + PATH, json={"query": q, **body}, headers=AUTH)
    assert r.status_code == status, r.text
    return r.json()


def test_queries(estate):
    url, _, rg = estate
    mine = f"Resources | where resourceGroup == '{rg}'"
    out = query(url, f"{mine} | where type == 'microsoft.network/virtualnetworks' "
                     "| project name, location, env = tostring(tags.env), "
                     "prefix = tostring(properties.addressSpace.addressPrefixes[0]) | order by name asc")
    assert out["totalRecords"] == out["count"] == 3 and out["resultTruncated"] == "false"
    assert out["data"][0] == {"name": "vnet0", "location": "eastus", "env": "prod", "prefix": "10.0.0.0/16"}
    assert [r["env"] for r in out["data"]] == ["prod", "", "dev"]

    out = query(url, f"{mine} | summarize count() by location | order by count_ desc, location asc",
                options={"resultFormat": "table"}, subscriptions=[SUB])
    assert out["data"]["columns"] == [{"name": "location", "type": "string"}, {"name": "count_", "type": "integer"}]
    assert out["data"]["rows"] == [["eastus", 3], ["global", 1], ["westus", 1]]

    # Record sets have no location, so they are not resources of this table; secrets are never shown.
    names = [r["name"] for r in query(url, f"{mine} | project name | order by name asc")["data"]]
    assert len(names) == 5 and "@" not in names
    widget = query(url, f"{mine} | where type =~ 'Microsoft.Example/Widgets'")["data"][0]
    assert widget["properties"] == {"size": 3, "provisioningState": "Succeeded"}
    assert widget["subscriptionId"] == SUB and widget["resourceGroup"] == rg

    assert query(url, f"{mine} | count")["data"] == [{"Count": 5}]
    assert query(url, f"{mine}", subscriptions=["11111111-1111-1111-1111-111111111111"])["data"] == []
    containers = query(url, "ResourceContainers | where type =~ "
                            f"'microsoft.resources/subscriptions/resourcegroups' and name =~ '{rg}'")
    assert containers["data"][0]["location"] == "eastus"
    subs = query(url, "ResourceContainers | where type == 'microsoft.resources/subscriptions' "
                      "| project subscriptionId")
    assert {"subscriptionId": SUB} in subs["data"]


def test_paging(estate):
    url, _, rg = estate
    q = f"Resources | where resourceGroup == '{rg}' | project id, name | order by name asc"
    first = query(url, q, options={"$top": 2})
    assert (first["totalRecords"], first["count"], first["resultTruncated"]) == (5, 2, "false")
    seen = [r["name"] for r in first["data"]]
    token = first["$skipToken"]
    while token:
        page = query(url, q, options={"$top": 2, "$skipToken": token})
        seen += [r["name"] for r in page["data"]]
        token = page.get("$skipToken")
    assert len(seen) == 5 and len(set(seen)) == 5
    assert query(url, q, options={"$skip": 4})["count"] == 1
    # A token belongs to its query.
    query(url, q + " | where name != 'x'", status=400, options={"$skipToken": first["$skipToken"]})
    # Without the id column there is no next page.
    out = query(url, f"Resources | where resourceGroup == '{rg}' | project name", options={"$top": 2})
    assert out["resultTruncated"] == "true" and "$skipToken" not in out


@pytest.mark.parametrize("q", [
    "SecurityResources",
    "Resources | join (ResourceContainers) on subscriptionId",
    "Resources | mv-expand properties.subnets",
    "Resources | summarize dcount(type)",
    "Resources | summarize count() by properties.sku",
    "Resources | where nosuchcolumn == 'x'",
    "Resources | where location matches regex 'east.*'",
])
def test_outside_the_subset(mcle, q):
    assert query(mcle, q, status=400)["error"]["code"] == "InvalidQuery"


def test_unsupported_request_members(mcle):
    query(mcle, "Resources", status=400, managementGroups=["mg"])
    query(mcle, "Resources", status=400, options={"$top": 5000})


def test_rows_follow_read_access(https, monkeypatch):
    _, url, bundle = https
    reader = holder(https, monkeypatch, "Reader", AuthorizationManagementClient,
                    scope=f"/subscriptions/{SUB}/resourceGroups/scoped")
    http = https[0]
    for group in ("scoped", "hidden"):
        requests.put(f"{http}/subscriptions/{SUB}/resourceGroups/{group}?api-version=2021-04-01",
                     json={"location": "eastus"}, headers=AUTH).raise_for_status()
        requests.put(f"{http}/subscriptions/{SUB}/resourceGroups/{group}/providers/Microsoft.Example/widgets/{group}"
                     "?api-version=2020-01-01", json={"location": "eastus"}, headers=AUTH).raise_for_status()
    token = reader._config.credential.get_token("https://management.azure.com/.default").token
    with Enforced(http):
        r = requests.post(url + PATH, json={"query": "Resources | project name"},
                          headers={"Authorization": f"Bearer {token}"}, verify=bundle)
        containers = requests.post(url + PATH, json={"query": "ResourceContainers | project name"},
                                   headers={"Authorization": f"Bearer {token}"}, verify=bundle)
    assert r.status_code == 200, r.text
    assert r.json()["data"] == [{"name": "scoped"}]
    assert containers.json()["data"] == [{"name": "scoped"}], containers.text
