# Operations behind newer Azure and Google Terraform resources that the fixtures don't call.
# verifies(L1): azure/apimanagement: ApiManagementService_Update, ApiManagementService_ListByResourceGroup, NamedValue_Update, NamedValue_ListByService
# verifies(L1): azure/apimanagement: DelegationSettings_CreateOrUpdate, DelegationSettings_Update, DelegationSettings_GetEntityTag, DelegationSettings_ListSecrets
# verifies(L1): azure/apimanagement: SignInSettings_Update, SignInSettings_GetEntityTag, SignUpSettings_Update, SignUpSettings_GetEntityTag
# verifies(L1): azure/apimanagement: TenantAccess_Get, TenantAccess_Create, TenantAccess_Update, TenantAccess_GetEntityTag
# verifies(L1): azure/apimanagement: Policy_CreateOrUpdate, Policy_GetEntityTag, Policy_Delete, DeletedServices_ListBySubscription
# verifies(L1): azure/apimanagement: TenantAccess_RegeneratePrimaryKey, TenantAccess_RegenerateSecondaryKey
# verifies(L1): azure/appinsights: Workbooks_Update, Workbooks_ListByResourceGroup
# verifies(L1): azure/cognitiveservices: Accounts_Update, Accounts_ListByResourceGroup, Accounts_RegenerateKey, DeletedAccounts_List, Deployments_Update, Deployments_List
# verifies(L1): azure/consumption: Budgets_List
# verifies(L1): azure/loganalytics: SavedSearches_ListByWorkspace
# verifies(L1): gcp/iam: projects.roles.list, projects.roles.patch
# verifies(L1): gcp/monitoring: projects.notificationChannels.list, projects.notificationChannels.patch
# verifies(L1): gcp/monitoringv1: projects.dashboards.list, projects.dashboards.patch
from concurrent.futures import ThreadPoolExecutor

import requests

SUB = "/subscriptions/00000000-0000-0000-0000-000000000000"
RG = f"{SUB}/resourceGroups/rg1"


def arm(sandbox):
    url, sb = sandbox

    def call(method, path, api, body=None, ok=(200, 201, 202, 204)):
        r = requests.request(method, f"{url}{path}?api-version={api}", json=body, headers={
            "Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0.", "x-mcle-sandbox": sb["id"]})
        assert r.status_code in ok, (method, path, r.status_code, r.text)
        return r.json() if r.content else {}
    call("PUT", RG, "2021-04-01", {"location": "eastus"})
    return call


def google(sandbox, host):
    url, sb = sandbox

    def call(method, path, body=None, **params):
        r = requests.request(method, url + path, json=body, params=params, headers={
            "Host": host, "Authorization": "Bearer x", "x-mcle-sandbox": sb["id"]})
        assert r.ok, (method, path, r.status_code, r.text)
        return r.json()
    return call


def test_api_management(sandbox):
    call = arm(sandbox)
    api = "2022-08-01"
    svc = f"{RG}/providers/Microsoft.ApiManagement/service/apim1"
    call("PUT", svc, api, {"location": "eastus", "sku": {"name": "Developer", "capacity": 1},
                          "properties": {"publisherName": "p", "publisherEmail": "p@example.com"}})
    s = call("PATCH", svc, api, {"properties": {"publisherName": "q"}})
    assert s["properties"]["publisherName"] == "q" and s["properties"]["gatewayUrl"].startswith("https://apim1.")
    names = [x["name"] for x in call("GET", f"{RG}/providers/Microsoft.ApiManagement/service", api)["value"]]
    assert names == ["apim1"]

    call("PUT", f"{svc}/namedValues/nv", api, {"properties": {"displayName": "nv", "value": "a"}})
    call("PATCH", f"{svc}/namedValues/nv", api, {"properties": {"value": "b"}})
    values = call("GET", f"{svc}/namedValues", api)["value"]
    assert [v["properties"]["value"] for v in values] == ["b"]
    call("PUT", f"{svc}/namedValues/hidden", api, {"properties": {"displayName": "hidden", "value": "s", "secret": True}})
    assert "value" not in call("GET", f"{svc}/namedValues/hidden", api)["properties"]

    d = f"{svc}/portalsettings/delegation"
    call("PUT", d, api, {"properties": {"url": "https://d.example.com", "validationKey": "dmFs"}})
    call("PATCH", d, api, {"properties": {"subscriptions": {"enabled": True}}})
    call("HEAD", d, api)
    got = call("GET", d, api)["properties"]
    assert got["url"] == "https://d.example.com" and got["subscriptions"]["enabled"] is True
    assert "validationKey" not in got
    assert call("POST", f"{d}/listSecrets", api)["validationKey"] == "dmFs"
    for kind in ["signin", "signup"]:
        call("PATCH", f"{svc}/portalsettings/{kind}", api, {"properties": {"enabled": True}})
        call("HEAD", f"{svc}/portalsettings/{kind}", api)
        assert call("GET", f"{svc}/portalsettings/{kind}", api)["properties"]["enabled"] is True

    t = f"{svc}/tenant/access"
    assert call("GET", t, api)["properties"]["enabled"] is False
    call("PUT", t, api, {"properties": {"enabled": True}})
    url, sb = sandbox
    headers = {"Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0.", "x-mcle-sandbox": sb["id"]}
    patched = requests.patch(f"{url}{t}?api-version={api}", json={"properties": {"enabled": True}}, headers=headers)
    assert patched.status_code == 200 and patched.headers["ETag"]
    assert requests.head(f"{url}{t}?api-version={api}", headers=headers).headers["ETag"] == patched.headers["ETag"]
    assert call("PATCH", t, api, {"properties": {"enabled": False}})["properties"]["enabled"] is False
    before = call("POST", f"{t}/listSecrets", api)
    call("POST", f"{t}/regeneratePrimaryKey", api)
    after = call("POST", f"{t}/listSecrets", api)
    assert after["primaryKey"] != before["primaryKey"] and after["secondaryKey"] == before["secondaryKey"]
    call("POST", f"{t}/regenerateSecondaryKey", api)
    assert call("POST", f"{t}/listSecrets", api)["secondaryKey"] != before["secondaryKey"]
    start = call("POST", f"{t}/listSecrets", api)
    with ThreadPoolExecutor(4) as pool:
        jobs = [pool.submit(call, "PATCH", t, api, {"properties": {"enabled": False}}) for _ in range(3)]
        jobs.append(pool.submit(call, "POST", f"{t}/regeneratePrimaryKey", api))
        for j in jobs:
            j.result()
    assert call("POST", f"{t}/listSecrets", api)["primaryKey"] != start["primaryKey"]
    call("HEAD", t, api)
    assert call("GET", t, api)["properties"]["enabled"] is False

    p = f"{svc}/policies/policy"
    call("PUT", p, api, {"properties": {"format": "xml", "value": "<policies/>"}})
    call("HEAD", p, api)
    assert call("GET", p, api)["properties"]["value"] == "<policies/>"
    call("DELETE", p, api)
    assert "forward-request" in call("GET", p, api)["properties"]["value"]

    call("DELETE", svc, api)
    deleted = call("GET", f"{SUB}/providers/Microsoft.ApiManagement/deletedservices", api)["value"]
    assert [x["name"] for x in deleted] == ["apim1"]
    call("PUT", svc, api, {"location": "eastus", "sku": {"name": "Developer", "capacity": 1},
                          "properties": {"publisherName": "p", "publisherEmail": "p@example.com"}}, ok=(409,))
    call("PUT", f"{SUB}/resourceGroups/rg2", "2021-04-01", {"location": "eastus"})
    call("PUT", f"{SUB}/resourceGroups/rg2/providers/Microsoft.ApiManagement/service/apim1", api,
         {"location": "eastus", "properties": {"restore": True}}, ok=(400,))
    restored = call("PUT", svc, api, {"location": "eastus", "properties": {"restore": True}})
    assert restored["properties"]["publisherName"] == "q"
    assert call("GET", f"{SUB}/providers/Microsoft.ApiManagement/deletedservices", api)["value"] == []
    assert call("GET", svc, api)["name"] == "apim1"

    deleted_list = f"{SUB}/providers/Microsoft.ApiManagement/deletedservices"
    for _ in range(5):
        with ThreadPoolExecutor(2) as pool:
            jobs = [pool.submit(call, "DELETE", svc, api, None, (200, 202, 204, 404)),
                    pool.submit(call, "PUT", svc, api, {"location": "eastus", "properties": {"restore": True}},
                                (200, 201, 404, 409))]
            for j in jobs:
                j.result()
        live = call("GET", svc, api, ok=(200, 404)).get("name") == "apim1"
        tombstones = call("GET", deleted_list, api)["value"]
        assert live != bool(tombstones), (live, tombstones)
        if not live:
            call("PUT", svc, api, {"location": "eastus", "properties": {"restore": True}})


def test_cognitive_workbook_budget_saved_search(sandbox):
    call = arm(sandbox)
    api = "2025-06-01"
    acct = f"{RG}/providers/Microsoft.CognitiveServices/accounts/ai1"
    call("PUT", acct, api, {"location": "eastus", "kind": "OpenAI", "sku": {"name": "S0"}})
    a = call("PATCH", acct, api, {"tags": {"a": "b"}})
    call("PATCH", acct, api, {"properties": {"customSubDomainName": "ai1"}})
    unchanged = call("GET", acct, api)
    call("PATCH", acct, api, {"properties": None}, ok=(400,))
    assert call("GET", acct, api) == unchanged and unchanged["properties"]["customSubDomainName"] == "ai1"
    assert a["tags"] == {"a": "b"} and a["properties"]["endpoint"] == "https://ai1.cognitiveservices.azure.com/"
    listed = call("GET", f"{RG}/providers/Microsoft.CognitiveServices/accounts", api)["value"]
    assert [x["name"] for x in listed] == ["ai1"]
    before = call("POST", f"{acct}/listKeys", api)
    keys = call("POST", f"{acct}/regenerateKey", api, {"keyName": "Key1"})
    assert keys["key1"] != before["key1"] and keys["key2"] == before["key2"]
    assert call("POST", f"{acct}/listKeys", api) == keys
    assert "_keys" not in call("GET", acct, api)
    for _ in range(5):
        start = call("POST", f"{acct}/listKeys", api)
        with ThreadPoolExecutor(2) as pool:
            for j in [pool.submit(call, "POST", f"{acct}/regenerateKey", api, {"keyName": k}) for k in ("Key1", "Key2")]:
                j.result()
        end = call("POST", f"{acct}/listKeys", api)
        assert end["key1"] != start["key1"] and end["key2"] != start["key2"]
    dep = f"{acct}/deployments/d1"
    call("PUT", dep, api, {"sku": {"name": "Standard", "capacity": 1},
                          "properties": {"model": {"format": "OpenAI", "name": "m", "version": "1"}}})
    call("PATCH", dep, api, {"sku": {"name": "Standard", "capacity": 2}})
    assert [d["sku"]["capacity"] for d in call("GET", f"{acct}/deployments", api)["value"]] == [2]
    call("DELETE", acct, api)
    deleted = call("GET", f"{SUB}/providers/Microsoft.CognitiveServices/deletedAccounts", api)["value"]
    assert [x["name"] for x in deleted] == ["ai1"]

    wb = f"{RG}/providers/Microsoft.Insights/workbooks/85b3e8bb-fc93-40be-83f2-98f6bec18ba0"
    call("PUT", wb, "2022-04-01", {"location": "eastus", "kind": "shared",
                                   "properties": {"displayName": "w", "serializedData": "{}", "category": "workbook"}})
    call("PATCH", wb, "2022-04-01", {"tags": {"a": "b"}})
    books = call("GET", f"{RG}/providers/Microsoft.Insights/workbooks", "2022-04-01", ok=(200,))["value"]
    assert [b["tags"] for b in books] == [{"a": "b"}]

    budget = f"{RG}/providers/Microsoft.Consumption/budgets/b1"
    call("PUT", budget, "2019-10-01", {"properties": {"amount": 10, "category": "Cost", "timeGrain": "Monthly"}})
    assert [b["name"] for b in call("GET", f"{RG}/providers/Microsoft.Consumption/budgets", "2019-10-01")["value"]] == ["b1"]

    ws = f"{RG}/providers/Microsoft.OperationalInsights/workspaces/law1"
    call("PUT", ws, "2025-07-01", {"location": "eastus"})
    call("PUT", f"{ws}/savedSearches/s1", "2025-07-01",
         {"properties": {"category": "c", "displayName": "s", "query": "Heartbeat"}})
    assert [s["name"] for s in call("GET", f"{ws}/savedSearches", "2025-07-01")["value"]] == ["s1"]


def test_google_roles_channels_dashboards(sandbox):
    iam = google(sandbox, "iam.googleapis.com")
    iam("POST", "/v1/projects/p1/roles", {"roleId": "role1", "role": {"title": "t", "includedPermissions": ["a.b.c"]}})
    r = iam("PATCH", "/v1/projects/p1/roles/role1", {"title": "u"}, updateMask="title")
    assert r["title"] == "u" and r["includedPermissions"] == ["a.b.c"]
    assert [x["name"] for x in iam("GET", "/v1/projects/p1/roles")["roles"]] == ["projects/p1/roles/role1"]

    mon = google(sandbox, "monitoring.googleapis.com")
    ch = mon("POST", "/v3/projects/p1/notificationChannels", {"type": "email", "displayName": "a",
                                                              "labels": {"email_address": "a@example.com"}})
    ch = mon("PATCH", f"/v3/{ch['name']}", {"displayName": "b"}, updateMask="displayName")
    assert ch["displayName"] == "b"
    assert [c["name"] for c in mon("GET", "/v3/projects/p1/notificationChannels")["notificationChannels"]] == [ch["name"]]

    d = mon("POST", "/v1/projects/p1/dashboards", {"displayName": "d", "gridLayout": {"widgets": []}})
    d = mon("PATCH", f"/v1/{d['name']}", {"displayName": "e", "etag": d["etag"], "gridLayout": {"widgets": []}})
    assert d["displayName"] == "e"
    assert [x["name"] for x in mon("GET", "/v1/projects/p1/dashboards")["dashboards"]] == [d["name"]]
