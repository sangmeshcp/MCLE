# verifies(L2): gcp/iamv2: policies.createPolicy, policies.get, policies.listPolicies, policies.update, policies.delete, policies.operations.get
import base64
import json

import pytest
import requests
from google.api_core.client_options import ClientOptions
from google.api_core.exceptions import AlreadyExists, BadRequest, Conflict, NotFound
from google.auth.credentials import AnonymousCredentials
from google.cloud import iam_v2, resourcemanager_v3, secretmanager
from google.iam.v1 import policy_pb2
from google.type import expr_pb2

from conftest import start

P = "limitsproj"
READER = "reader@limitsproj.iam.gserviceaccount.com"
ATTACH = f"cloudresourcemanager.googleapis.com%2Fprojects%2F{P}"
PARENT = f"policies/{ATTACH}/denypolicies"


def opts(url):
    return dict(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=url))


@pytest.fixture(scope="module")
def url():
    yield from start()


def token(url, email):
    assertion = "e30." + base64.urlsafe_b64encode(json.dumps({
        "iss": email, "scope": "https://www.googleapis.com/auth/cloud-platform",
        "aud": f"{url}/token"}).encode()).rstrip(b"=").decode() + ".sig"
    return requests.post(f"{url}/token", data={
        "grant_type": "urn:ietf:params:oauth:grant-type:jwt-bearer", "assertion": assertion}).json()["access_token"]


def enforced(url, fn):
    requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"})
    try:
        return fn()
    finally:
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": "audit"})


def secrets(url, *names):
    sm = secretmanager.SecretManagerServiceClient(**opts(url))
    for n in names:
        try:
            sm.create_secret(request={"parent": f"projects/{P}", "secret_id": n, "secret": {"replication": {"automatic": {}}}})
        except (AlreadyExists, Conflict):
            pass
    return sm


def test_conditional_bindings(url):
    secrets(url, "prod-db", "dev-db")
    crm = resourcemanager_v3.ProjectsClient(**opts(url))
    policy = crm.get_iam_policy(request={"resource": f"projects/{P}", "options": {"requested_policy_version": 3}})
    binding = policy_pb2.Binding(
        role="roles/secretmanager.viewer", members=[f"serviceAccount:{READER}"],
        condition=expr_pb2.Expr(title="prod only", expression=f"resource.name.startsWith('projects/{P}/secrets/prod-')"))
    policy.bindings.append(binding)
    with pytest.raises(BadRequest):
        crm.set_iam_policy(request={"resource": f"projects/{P}", "policy": policy})
    policy.version = 3
    crm.set_iam_policy(request={"resource": f"projects/{P}", "policy": policy})

    v3 = crm.get_iam_policy(request={"resource": f"projects/{P}", "options": {"requested_policy_version": 3}})
    assert v3.version == 3 and v3.bindings[0].condition.title == "prod only"
    v1 = crm.get_iam_policy(request={"resource": f"projects/{P}"})
    assert v1.version == 1 and v1.bindings[0].role.startswith("roles/secretmanager.viewer_withcond_")
    assert not v1.bindings[0].HasField("condition")

    h = {"Authorization": f"Bearer {token(url, READER)}"}
    prod, dev = enforced(url, lambda: (
        requests.get(f"{url}/v1/projects/{P}/secrets/prod-db", headers=h),
        requests.get(f"{url}/v1/projects/{P}/secrets/dev-db", headers=h)))
    assert prod.status_code == 200
    assert dev.status_code == 403 and dev.json()["error"]["status"] == "PERMISSION_DENIED"


def test_deny_policies(url):
    secrets(url, "prod-db")
    crm = resourcemanager_v3.ProjectsClient(**opts(url))
    policy = crm.get_iam_policy(request={"resource": f"projects/{P}", "options": {"requested_policy_version": 3}})
    policy.version = 3
    policy.bindings.append(policy_pb2.Binding(role="roles/secretmanager.admin", members=[f"serviceAccount:{READER}"]))
    crm.set_iam_policy(request={"resource": f"projects/{P}", "policy": policy})

    pc = iam_v2.PoliciesClient(**opts(url))
    rule = iam_v2.DenyRule(
        denied_principals=[f"principal://iam.googleapis.com/projects/-/serviceAccounts/{READER}"],
        denied_permissions=["secretmanager.googleapis.com/secrets.delete"],
        denial_condition=expr_pb2.Expr(expression=f"resource.name.startsWith('projects/{P}/secrets/prod-')"))
    created = pc.create_policy(request={
        "parent": PARENT, "policy_id": "no-prod-deletes",
        "policy": {"display_name": "No prod deletes", "rules": [{"deny_rule": rule}]}}).result()
    assert created.kind == "DenyPolicy" and created.name.endswith("/denypolicies/no-prod-deletes")
    assert created.rules[0].deny_rule.denied_permissions == ["secretmanager.googleapis.com/secrets.delete"]
    with pytest.raises(Conflict):
        pc.create_policy(request={"parent": PARENT, "policy_id": "no-prod-deletes",
                                  "policy": {"rules": [{"deny_rule": rule}]}}).result()
    got = pc.get_policy(name=f"{PARENT}/no-prod-deletes")
    assert got.display_name == "No prod deletes" and got.etag == created.etag
    listed = list(pc.list_policies(parent=PARENT))
    assert [p.name for p in listed] == [created.name] and not listed[0].rules

    h = {"Authorization": f"Bearer {token(url, READER)}"}
    deny = enforced(url, lambda: requests.delete(f"{url}/v1/projects/{P}/secrets/prod-db", headers=h))
    assert deny.status_code == 403 and deny.json()["error"]["details"][0]["reason"] == "IAM_PERMISSION_DENIED"
    reason = requests.get(f"{url}/_mcle/iam/explain", params={"request_id": deny.headers["x-mcle-request-id"]}).json()
    assert "denied by IAM deny policy" in reason["outcome"]["decision"]["reason"]

    op = pc.update_policy(request={"policy": {"name": got.name, "etag": got.etag, "display_name": "renamed",
                                              "rules": [{"deny_rule": rule}]}})
    assert op.result().display_name == "renamed"
    assert pc._transport.operations_client.get_operation(op.operation.name).done
    with pytest.raises(Conflict):
        pc.update_policy(request={"policy": {"name": got.name, "etag": got.etag, "rules": [{"deny_rule": rule}]}}).result()
    pc.delete_policy(name=got.name).result()
    with pytest.raises(NotFound):
        pc.get_policy(name=got.name)
    gone = enforced(url, lambda: requests.get(f"{url}/v1/projects/{P}/secrets/prod-db", headers=h))
    assert gone.status_code == 200


def test_a_condition_mcle_cannot_judge_grants_nothing_and_lifts_no_deny(url):
    sm = secrets(url, "tagged")
    other = "other@limitsproj.iam.gserviceaccount.com"
    crm = resourcemanager_v3.ProjectsClient(**opts(url))
    policy = crm.get_iam_policy(request={"resource": f"projects/{P}", "options": {"requested_policy_version": 3}})
    policy.version = 3
    policy.bindings.append(policy_pb2.Binding(role="roles/secretmanager.admin", members=[f"serviceAccount:{READER}"]))
    policy.bindings.append(policy_pb2.Binding(
        role="roles/secretmanager.admin", members=[f"serviceAccount:{other}"],
        condition=expr_pb2.Expr(title="regex", expression="resource.name.matches('.*')")))
    crm.set_iam_policy(request={"resource": f"projects/{P}", "policy": policy})
    rule = iam_v2.DenyRule(
        denied_principals=[f"principal://iam.googleapis.com/projects/-/serviceAccounts/{READER}"],
        denied_permissions=["secretmanager.googleapis.com/secrets.get"],
        denial_condition=expr_pb2.Expr(expression="resource.matchTag('123/env', 'prod')"))
    pc = iam_v2.PoliciesClient(**opts(url))
    pc.create_policy(request={"parent": PARENT, "policy_id": "tagged",
                              "policy": {"rules": [{"deny_rule": rule}]}}).result()

    def get(who):
        return requests.get(f"{url}/v1/{sm.secret_path(P, 'tagged')}",
                            headers={"Authorization": f"Bearer {token(url, who)}"})

    try:
        denied, ungranted = enforced(url, lambda: (get(READER), get(other)))
        assert denied.status_code == 403 and ungranted.status_code == 403
    finally:
        pc.delete_policy(name=f"{PARENT}/tagged").result()
