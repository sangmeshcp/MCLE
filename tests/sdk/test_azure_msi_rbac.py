# verifies(L2): azure/msi: UserAssignedIdentities_CreateOrUpdate
"""A user-assigned identity's principal id is the object id its tokens carry, so a role
assignment to it counts."""
import base64
import json
import uuid

import pytest
import requests
from azure.mgmt.msi.models import Identity

from conftest import start
from test_azure_msi_mgmt import RG, SUB, msi  # noqa: F401


@pytest.fixture(scope="module")
def mcle():
    yield from start()


def test_principal_id_is_the_tokens_object_id(msi, mcle):
    identity = msi.user_assigned_identities.create_or_update(RG, "rbac-id", Identity(location="eastus"))
    token = requests.get(f"{mcle}/metadata/identity/oauth2/token", headers={"Metadata": "true"},
                         params={"api-version": "2018-02-01", "resource": "https://vault.azure.net",
                                 "client_id": identity.client_id}).json()["access_token"]
    payload = token.split(".")[1]
    claims = json.loads(base64.urlsafe_b64decode(payload + "=" * (-len(payload) % 4)))
    assert claims["oid"] == identity.principal_id
    principal = uuid.UUID(identity.principal_id)
    assert principal.version == 4 and principal.variant == uuid.RFC_4122
    # What an earlier release saved: the same id marked version 5, in the identity and an assignment.
    old = f"{identity.principal_id[:14]}5{identity.principal_id[15:]}"
    scope = f"/subscriptions/{SUB}/resourceGroups/{RG}"
    path = f"{scope}/providers/Microsoft.Authorization/roleAssignments/{uuid.uuid4()}?api-version=2022-04-01"
    role = f"/subscriptions/{SUB}/providers/Microsoft.Authorization/roleDefinitions/acdd72a7-3385-48ef-bd42-f606fba81ae7"
    bearer = {"Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."}
    requests.put(f"{mcle}{path}", headers=bearer, json={"properties": {
        "roleDefinitionId": role, "principalId": identity.principal_id}}).raise_for_status()
    saved = requests.get(f"{mcle}/_mcle/state/export").text
    assert identity.principal_id in saved
    requests.post(f"{mcle}/_mcle/state/import", data=saved.replace(identity.principal_id, old),
                  headers={"content-type": "application/json"}).raise_for_status()
    assert msi.user_assigned_identities.get(RG, "rbac-id").principal_id == identity.principal_id
    assert requests.get(f"{mcle}{path}", headers=bearer).json()["properties"]["principalId"] == identity.principal_id
