# verifies(L2): azure/msi: UserAssignedIdentities_CreateOrUpdate
"""A user-assigned identity's principal id is the object id its tokens carry, so a role
assignment to it counts."""
import base64
import json

import requests
from azure.mgmt.msi.models import Identity

from test_azure_msi_mgmt import RG, msi  # noqa: F401


def test_principal_id_is_the_tokens_object_id(msi, mcle):
    identity = msi.user_assigned_identities.create_or_update(RG, "rbac-id", Identity(location="eastus"))
    token = requests.get(f"{mcle}/metadata/identity/oauth2/token", headers={"Metadata": "true"},
                         params={"api-version": "2018-02-01", "resource": "https://vault.azure.net",
                                 "client_id": identity.client_id}).json()["access_token"]
    payload = token.split(".")[1]
    claims = json.loads(base64.urlsafe_b64decode(payload + "=" * (-len(payload) % 4)))
    assert claims["oid"] == identity.principal_id
