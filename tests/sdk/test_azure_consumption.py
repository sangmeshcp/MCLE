"""Consumption budgets through Microsoft's client."""
# verifies(L2): azure/consumption: Budgets_CreateOrUpdate, Budgets_Get, Budgets_List, Budgets_Delete
import datetime as dt
import uuid

import pytest
import requests
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.consumption import ConsumptionManagementClient

from conftest import start
from test_azure_rbac import clients, oid

SUB = "00000000-0000-0000-0000-000000000000"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


def budget(**properties):
    month = dt.date.today().replace(day=1)
    return {"properties": {
        "category": "Cost", "amount": 100, "timeGrain": "Monthly",
        "timePeriod": {"startDate": f"{month.isoformat()}T00:00:00Z"},
        "notifications": {"half": {"enabled": True, "operator": "GreaterThan", "threshold": 50,
                                   "contactEmails": ["ops@example.com"]}},
        **properties}}


def test_budgets(mcle):
    client = ConsumptionManagementClient(_UnusedCredential(), SUB, base_url=mcle, authentication_policy=_Bearer())
    group = f"budgets-{uuid.uuid4().hex[:8]}"
    requests.put(f"{mcle}/subscriptions/{SUB}/resourcegroups/{group}?api-version=2021-04-01",
                 json={"location": "eastus"}, headers={"Host": "management.azure.com"}).raise_for_status()
    for scope in [f"subscriptions/{SUB}", f"subscriptions/{SUB}/resourceGroups/{group}"]:
        made = client.budgets.create_or_update(scope, "monthly", budget())
        assert made.name == "monthly" and made.amount == 100 and made.e_tag
        assert made.current_spend.amount == 0 and made.time_period.end_date.year == made.time_period.start_date.year + 10
        assert client.budgets.get(scope, "monthly").e_tag == made.e_tag
        assert [b.name for b in client.budgets.list(scope) if b.id == made.id] == ["monthly"]

        update = budget(amount=200)
        update["eTag"] = made.e_tag
        changed = client.budgets.create_or_update(scope, "monthly", update)
        assert changed.amount == 200 and changed.e_tag != made.e_tag
        with pytest.raises(HttpResponseError) as e:
            client.budgets.create_or_update(scope, "monthly", update)
        assert e.value.status_code == 412

        client.budgets.delete(scope, "monthly")
        with pytest.raises(ResourceNotFoundError):
            client.budgets.get(scope, "monthly")
        with pytest.raises(ResourceNotFoundError):
            client.budgets.delete(scope, "monthly")


def test_budgets_are_checked(mcle):
    url = f"{mcle}/subscriptions/{SUB}/providers/Microsoft.Consumption/budgets/bad?api-version=2019-10-01"
    note = {"enabled": True, "operator": "GreaterThan", "threshold": 50, "contactEmails": ["ops@example.com"]}
    for wrong in [{"category": "Usage"}, {"amount": "1"}, {"timeGrain": "Daily"},
                  {"timePeriod": {"startDate": "2026-01-02T00:00:00Z"}},
                  {"timePeriod": {"startDate": "2016-01-01T00:00:00Z"}},
                  {"notifications": {"n": {**note, "threshold": 1001}}},
                  {"notifications": {"n": {**note, "contactEmails": []}}},
                  {"notifications": {str(i): note for i in range(6)}}]:
        answer = requests.put(url, json=budget(**wrong), headers={"Host": "management.azure.com"})
        assert answer.status_code == 400 and answer.json()["error"]["code"] == "BadRequest", (wrong, answer.text)
    assert requests.get(url, headers={"Host": "management.azure.com"}).status_code == 404


def test_allow_and_deny(tmp_path_factory, monkeypatch):
    emulator = start()
    url = next(emulator)
    try:
        bundle = tmp_path_factory.mktemp("ca") / "ca.pem"
        bundle.write_bytes(requests.get(f"{url}/_mcle/ca.pem").content)
        https = url.replace("http://", "https://")
        _, admin, resources = clients(https, monkeypatch, str(bundle), "admin-app")
        resources.resource_groups.create_or_update("rbac", {"location": "eastus"})
        reader, _, _ = clients(https, monkeypatch, str(bundle), "cost-reader")
        scope = f"subscriptions/{SUB}"
        role = f"/{scope}/providers/Microsoft.Authorization/roleDefinitions/acdd72a7-3385-48ef-bd42-f606fba81ae7"
        admin.role_assignments.create(f"/{scope}", str(uuid.uuid4()), {"role_definition_id": role,
                                                                       "principal_id": oid(reader)})
        client = ConsumptionManagementClient(reader, SUB, base_url=https,
                                             credential_scopes=["https://management.azure.com/.default"])
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"}).raise_for_status()
        assert list(client.budgets.list(scope)) == []
        with pytest.raises(HttpResponseError) as e:
            client.budgets.create_or_update(scope, "no", budget())
        assert e.value.status_code == 403
    finally:
        next(emulator, None)
