# verifies(L1): gcp/iam: projects.roles.create, projects.roles.get, projects.roles.list, projects.roles.patch
# verifies(L1): gcp/iam: projects.locations.workloadIdentityPools.create, projects.locations.workloadIdentityPools.get, projects.locations.workloadIdentityPools.list, projects.locations.workloadIdentityPools.patch
# verifies(L1): gcp/iam: projects.locations.workloadIdentityPools.providers.create, projects.locations.workloadIdentityPools.providers.get, projects.locations.workloadIdentityPools.providers.list, projects.locations.workloadIdentityPools.providers.patch
import pytest
import requests

from conftest import start

P = "rolesproj"


@pytest.fixture(scope="module")
def url():
    yield from start()


def test_custom_roles(url):
    base = f"{url}/v1/projects/{P}/roles"
    role = requests.post(base, json={"roleId": "deployer", "role": {
        "title": "Deployer", "includedPermissions": ["storage.objects.get"], "stage": "BETA"}}).json()
    assert role["name"] == f"projects/{P}/roles/deployer" and role["title"] == "Deployer"
    assert role["stage"] == "BETA" and role["includedPermissions"] == ["storage.objects.get"] and role["etag"]
    assert requests.post(base, json={"roleId": "deployer", "role": {}}).status_code == 409
    assert requests.post(base, json={"roleId": "bad id", "role": {}}).status_code == 400
    assert requests.get(f"{base}/deployer").json() == role
    assert requests.get(f"{base}/missing").status_code == 404

    masked = requests.patch(f"{base}/deployer", params={"updateMask": "title"},
                            json={"title": "Release", "description": "ignored"}).json()
    assert masked["title"] == "Release" and "description" not in masked and masked["etag"] != role["etag"]
    full = requests.patch(f"{base}/deployer", json={"description": "ships", "includedPermissions": ["a.b.c", "d.e.f"]}).json()
    assert full["description"] == "ships" and full["includedPermissions"] == ["a.b.c", "d.e.f"] and full["title"] == "Release"

    stale = requests.patch(f"{base}/deployer", json={"title": "Late", "etag": role["etag"]})
    assert stale.status_code == 409 and stale.json()["error"]["status"] == "ABORTED"
    fresh = requests.patch(f"{base}/deployer", json={"title": "Fresh", "etag": full["etag"]})
    assert fresh.status_code == 200 and fresh.json()["title"] == "Fresh"
    assert requests.patch(f"{base}/missing", json={"title": "x"}).status_code == 404

    for name in ("auditor", "builder"):
        requests.post(base, json={"roleId": name, "role": {"title": name}})
    first = requests.get(base, params={"pageSize": 2}).json()
    assert len(first["roles"]) == 2 and first["nextPageToken"]
    rest = requests.get(base, params={"pageSize": 2, "pageToken": first["nextPageToken"]}).json()
    assert len(rest["roles"]) == 1 and "nextPageToken" not in rest
    assert sorted(r["name"].rsplit("/", 1)[1] for r in first["roles"] + rest["roles"]) == ["auditor", "builder", "deployer"]
    assert requests.get(f"{url}/v1/projects/other/roles").json().get("roles", []) == []


def test_workload_identity_pools_and_providers(url):
    pools = f"{url}/v1/projects/{P}/locations/global/workloadIdentityPools"
    op = requests.post(pools, params={"workloadIdentityPoolId": "ci-pool"}, json={"displayName": "CI", "description": "builds"}).json()
    assert op["done"] is True and op["response"]["name"] == f"projects/{P}/locations/global/workloadIdentityPools/ci-pool"
    assert requests.post(pools, params={"workloadIdentityPoolId": "ci-pool"}, json={}).status_code == 409
    pool = requests.get(f"{pools}/ci-pool").json()
    assert pool["displayName"] == "CI" and pool["state"] == "ACTIVE" and pool["description"] == "builds"
    assert requests.get(f"{pools}/missing").status_code == 404

    patched = requests.patch(f"{pools}/ci-pool", params={"updateMask": "displayName"},
                             json={"displayName": "Builds", "description": "ignored"}).json()
    assert patched["done"] is True
    pool = requests.get(f"{pools}/ci-pool").json()
    assert pool["displayName"] == "Builds" and pool["description"] == "builds"
    assert requests.patch(f"{pools}/missing", params={"updateMask": "displayName"}, json={}).status_code == 404

    for name in ("deploy", "release"):
        requests.post(pools, params={"workloadIdentityPoolId": name}, json={})
    got = requests.get(pools).json()["workloadIdentityPools"]
    assert sorted(p["name"].rsplit("/", 1)[1] for p in got) == ["ci-pool", "deploy", "release"]
    first = requests.get(pools, params={"pageSize": 2}).json()
    assert len(first["workloadIdentityPools"]) == 2 and first["nextPageToken"]
    rest = requests.get(pools, params={"pageSize": 2, "pageToken": first["nextPageToken"]}).json()
    assert len(rest["workloadIdentityPools"]) == 1

    providers = f"{pools}/ci-pool/providers"
    mapping = {"google.subject": "assertion.sub"}
    created = requests.post(providers, params={"workloadIdentityPoolProviderId": "github"}, json={
        "oidc": {"issuerUri": "https://token.example.com"}, "attributeMapping": mapping}).json()
    assert created["done"] is True
    assert requests.post(providers, params={"workloadIdentityPoolProviderId": "github"}, json={}).status_code == 409
    prov = requests.get(f"{providers}/github").json()
    assert prov["name"] == f"projects/{P}/locations/global/workloadIdentityPools/ci-pool/providers/github"
    assert prov["oidc"] == {"issuerUri": "https://token.example.com"} and prov["attributeMapping"] == mapping
    assert prov["state"] == "ACTIVE"
    assert requests.get(f"{providers}/missing").status_code == 404

    requests.patch(f"{providers}/github", params={"updateMask": "displayName"}, json={"displayName": "GitHub"})
    assert requests.get(f"{providers}/github").json()["displayName"] == "GitHub"
    listed = requests.get(providers).json()["workloadIdentityPoolProviders"]
    assert [p["name"].rsplit("/", 1)[1] for p in listed] == ["github"]
    assert requests.get(f"{pools}/deploy/providers").json().get("workloadIdentityPoolProviders", []) == []

    missing = f"{pools}/nopool/providers"
    assert requests.post(missing, params={"workloadIdentityPoolProviderId": "p"}, json={}).status_code == 404
    assert requests.get(missing).status_code == 404
