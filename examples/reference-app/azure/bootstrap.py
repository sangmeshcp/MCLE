"""Gives the identity that runs Terraform and the checks the roles a deployer holds.

A real subscription already has them. MCLE models RBAC only once a role assignment exists, and
from then on judges every caller, the administrator too.
"""

import base64
import json
import os
import uuid

from azure.identity import ClientSecretCredential
from azure.mgmt.authorization import AuthorizationManagementClient

subscription = os.environ["AZURE_SUBSCRIPTION_ID"]
credential = ClientSecretCredential(
    os.environ["AZURE_TENANT_ID"],
    os.environ["AZURE_CLIENT_ID"],
    os.environ["AZURE_CLIENT_SECRET"],
    authority=os.environ["AZURE_AUTHORITY_HOST"],
    disable_instance_discovery=True,
)
assignments = AuthorizationManagementClient(
    credential,
    subscription,
    base_url=os.environ["AZURE_RESOURCE_MANAGER_ENDPOINT"],
    credential_scopes=["https://management.azure.com/.default"],
).role_assignments
scope = f"/subscriptions/{subscription}"
claims = credential.get_token("https://management.azure.com/.default").token.split(".")[1]
principal = json.loads(base64.urlsafe_b64decode(claims + "=" * (-len(claims) % 4)))["oid"]
for role in [
    "8e3af657-a8ff-443c-a75c-2fe8c4bcb635",  # Owner
    "00482a5a-887f-4fb3-b363-3b7fe8e74483",  # Key Vault Administrator
    "5ae67dd6-50cb-40e7-96ff-dc2bfa4b606b",  # App Configuration Data Owner
]:
    definition = f"{scope}/providers/Microsoft.Authorization/roleDefinitions/{role}"
    assignments.create(scope, str(uuid.uuid4()), {"role_definition_id": definition, "principal_id": principal})
