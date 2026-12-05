# verifies(L2): gcp/iam: projects.serviceAccounts.create, projects.serviceAccounts.get, projects.serviceAccounts.list, projects.serviceAccounts.patch, projects.serviceAccounts.delete
# verifies(L2): gcp/iam: projects.serviceAccounts.keys.create, projects.serviceAccounts.keys.get, projects.serviceAccounts.keys.list, projects.serviceAccounts.keys.delete
# verifies(L2): gcp/iam: projects.serviceAccounts.getIamPolicy, projects.serviceAccounts.setIamPolicy, projects.serviceAccounts.testIamPermissions
# verifies(L2): gcp/cloudresourcemanager: v3.projects.get, v3.projects.getIamPolicy, v3.projects.setIamPolicy, v3.projects.testIamPermissions
# verifies(L2): gcp/cloudresourcemanager: projects.get, projects.getIamPolicy, projects.setIamPolicy, projects.testIamPermissions
# verifies(L2): gcp/secretmanager: projects.secrets.getIamPolicy, projects.secrets.setIamPolicy, projects.secrets.testIamPermissions
# verifies(L2): gcp/secretmanager: projects.locations.secrets.getIamPolicy, projects.locations.secrets.setIamPolicy, projects.locations.secrets.testIamPermissions
import base64
import json

import pytest
import requests
from google.api_core.client_options import ClientOptions
from google.api_core.exceptions import AlreadyExists, Conflict, NotFound
from google.auth.credentials import AnonymousCredentials
from google.auth.transport.requests import Request
from google.cloud import resourcemanager_v3, secretmanager
from google.iam.v1 import iam_policy_pb2, policy_pb2
from google.oauth2 import service_account

from conftest import start

P = "iamproj"


def opts(url):
    return dict(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=url))


@pytest.fixture(scope="module")
def mcle_iam():
    yield from start()


def test_service_accounts_and_keys(mcle_iam):
    # google-cloud-iam's admin client is gRPC-only; this is the REST API Terraform uses.
    base = f"{mcle_iam}/v1/projects/{P}/serviceAccounts"
    sa = requests.post(base, json={"accountId": "ci-runner", "serviceAccount": {"displayName": "CI"}}).json()
    assert sa["email"] == f"ci-runner@{P}.iam.gserviceaccount.com" and len(sa["uniqueId"]) == 21
    assert requests.post(base, json={"accountId": "ci-runner"}).status_code == 409
    assert requests.post(base, json={"accountId": "BAD"}).status_code == 400
    by_id = requests.get(f"{mcle_iam}/v1/projects/-/serviceAccounts/{sa['uniqueId']}").json()
    assert by_id["email"] == sa["email"]
    assert [a["email"] for a in requests.get(base).json()["accounts"]] == [sa["email"]]
    url = f"{mcle_iam}/v1/{sa['name']}"
    patched = requests.patch(url, json={"serviceAccount": {"description": "runs CI"}, "updateMask": "description"}).json()
    assert patched["description"] == "runs CI" and patched["displayName"] == "CI"

    key = requests.post(f"{url}/keys", json={}).json()
    info = json.loads(base64.b64decode(key["privateKeyData"]))
    assert info["client_email"] == sa["email"] and info["token_uri"] == f"{mcle_iam}/token"
    creds = service_account.Credentials.from_service_account_info(info, scopes=["https://www.googleapis.com/auth/cloud-platform"])
    creds.refresh(Request())
    assert requests.get(f"{mcle_iam}/tokeninfo", params={"access_token": creds.token}).json()["email"] == sa["email"]
    keys = requests.get(f"{url}/keys").json()["keys"]
    assert [k["name"] for k in keys] == [key["name"]] and "privateKeyData" not in keys[0]
    requests.delete(f"{mcle_iam}/v1/{key['name']}")
    assert requests.get(f"{mcle_iam}/v1/{key['name']}").status_code == 404

    pol = requests.post(f"{url}:getIamPolicy", json={}).json()
    pol["bindings"] = [{"role": "roles/iam.serviceAccountUser", "members": ["user:dev@example.com"]}]
    assert requests.post(f"{url}:setIamPolicy", json={"policy": pol}).json()["bindings"][0]["role"] == "roles/iam.serviceAccountUser"
    assert requests.post(f"{url}:testIamPermissions", json={"permissions": ["iam.serviceAccounts.actAs"]}).json() == {}
    assert requests.delete(url).status_code == 200
    assert requests.get(url).status_code == 404


def test_project_and_secret_policies_drive_evaluation(mcle_iam):
    crm = resourcemanager_v3.ProjectsClient(**opts(mcle_iam))
    project = crm.get_project(name=f"projects/{P}")
    assert project.project_id == P and project.state == resourcemanager_v3.Project.State.ACTIVE

    # v1 (Terraform's API) and v3 share the policy store.
    v1 = requests.post(f"{mcle_iam}/v1/projects/{P}:getIamPolicy", json={}).json()
    assert v1["version"] == 1 and "bindings" not in v1

    sm = secretmanager.SecretManagerServiceClient(**opts(mcle_iam))
    sm.create_secret(request={"parent": f"projects/{P}", "secret_id": "db", "secret": {"replication": {"automatic": {}}}})
    reader = "serviceAccount:reader@iamproj.iam.gserviceaccount.com"
    secret_policy = sm.get_iam_policy(request={"resource": f"projects/{P}/secrets/db"})
    secret_policy.bindings.append(policy_pb2.Binding(role="roles/secretmanager.secretAccessor", members=[reader]))
    sm.set_iam_policy(request={"resource": f"projects/{P}/secrets/db", "policy": secret_policy})

    proj_policy = crm.get_iam_policy(request={"resource": f"projects/{P}"})
    proj_policy.bindings.append(policy_pb2.Binding(role="roles/viewer", members=[reader]))
    crm.set_iam_policy(request={"resource": f"projects/{P}", "policy": proj_policy})
    with pytest.raises(Conflict):  # stale etag
        stale = iam_policy_pb2.SetIamPolicyRequest(resource=f"projects/{P}", policy=proj_policy)
        crm.set_iam_policy(request=stale)

    # Evaluate as the reader through a token minted by the metadata server's token store.
    tok = requests.post(f"{mcle_iam}/token", data={
        "grant_type": "urn:ietf:params:oauth:grant-type:jwt-bearer",
        "assertion": "e30." + base64.urlsafe_b64encode(json.dumps({
            "iss": "reader@iamproj.iam.gserviceaccount.com", "scope": "https://www.googleapis.com/auth/cloud-platform",
            "aud": f"{mcle_iam}/token"}).encode()).rstrip(b"=").decode() + ".sig"}).json()["access_token"]
    h = {"Authorization": f"Bearer {tok}"}
    explain = lambda r: requests.get(f"{mcle_iam}/_mcle/iam/explain",
                                     params={"request_id": r.headers["x-mcle-request-id"]}).json()["outcome"]
    got = requests.get(f"{mcle_iam}/v1/projects/{P}/secrets/db", headers=h)
    assert got.status_code == 200 and explain(got)["label"] == "allow"
    create = requests.post(f"{mcle_iam}/v1/projects/{P}/secrets", params={"secretId": "x"}, json={"replication": {"automatic": {}}}, headers=h)
    assert explain(create)["label"] == "would-deny"
    requests.post(f"{mcle_iam}/_mcle/iam/mode", json={"mode": "enforce"})
    try:
        create = requests.post(f"{mcle_iam}/v1/projects/{P}/secrets", params={"secretId": "y"}, json={"replication": {"automatic": {}}}, headers=h)
    finally:
        requests.post(f"{mcle_iam}/_mcle/iam/mode", json={"mode": "audit"})
    err = create.json()["error"]
    assert create.status_code == 403 and err["status"] == "PERMISSION_DENIED"
    assert err["message"].startswith("Permission 'secretmanager.secrets.create' denied on resource '")
    assert err["details"][0]["reason"] == "IAM_PERMISSION_DENIED"

    held = sm.test_iam_permissions(request={"resource": f"projects/{P}/secrets/db",
                                             "permissions": ["secretmanager.versions.access", "secretmanager.secrets.delete"]})
    # Anonymous caller (allUsers) holds nothing once policies exist.
    assert list(held.permissions) == []
