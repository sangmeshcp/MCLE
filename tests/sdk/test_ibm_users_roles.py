# verifies(L2): ibm/usermanagement: invite_users, list_users, get_user_profile, update_user_profile, remove_user
# verifies(L2): ibm/iampolicymanagement: list_roles
from contextlib import contextmanager

import pytest
import requests
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import BearerTokenAuthenticator
from ibm_platform_services import IamPolicyManagementV1, UserManagementV1
from ibm_platform_services.user_management_v1 import InviteUser

from test_ibm_iam_resources import ACCOUNT, World
from conftest import start


@pytest.fixture(scope="module")
def world():
    for url in start():
        w = World(url)
        # An unrelated grant: without any policy, IAM is treated as not modelled.
        w.policy({"serviceName": "kms"})
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": "audit"}).raise_for_status()
        yield w


@contextmanager
def enforcing(url):
    mode = f"{url}/_mcle/iam/mode"
    requests.post(mode, json={"mode": "enforce"}).raise_for_status()
    try:
        yield
    finally:
        requests.post(mode, json={"mode": "audit"}).raise_for_status()


def client(cls, world, host, headers):
    c = cls(authenticator=BearerTokenAuthenticator(headers["authorization"].split()[1]))
    c.set_service_url(world.url)
    c.set_default_headers({"Host": host})
    return c


def status(fn, *a, **kw):
    with pytest.raises(ApiException) as e:
        fn(*a, **kw)
    return e.value.status_code


def test_users(world):
    um = client(UserManagementV1, world, "user-management.cloud.ibm.com", world.admin)
    made = um.invite_users(ACCOUNT, users=[InviteUser(email="ann@example.com", account_role="Member")])
    assert made.get_status_code() == 202
    iam_id = made.get_result()["resources"][0]["id"]
    assert status(um.invite_users, ACCOUNT, users=[InviteUser(email="ann@example.com")]) == 409
    assert status(um.invite_users, ACCOUNT, users=[InviteUser(email="bo@example.com")],
                  access_groups=["g"]) == 400
    listed = um.list_users(ACCOUNT).get_result()
    assert [u["iam_id"] for u in listed["resources"]] == [iam_id]
    um.update_user_profile(ACCOUNT, iam_id, firstname="Ann", state="ACTIVE")
    got = um.get_user_profile(ACCOUNT, iam_id).get_result()
    assert (got["email"], got["firstname"], got["state"]) == ("ann@example.com", "Ann", "ACTIVE")
    other = client(UserManagementV1, world, "user-management.cloud.ibm.com", world.user)
    with enforcing(world.url):
        assert status(other.list_users, ACCOUNT) == 403
        assert status(other.remove_user, ACCOUNT, iam_id) == 403
    world.policy({"serviceName": "user-management"})
    with enforcing(world.url):
        assert other.list_users(ACCOUNT).get_status_code() == 200
        assert status(other.remove_user, ACCOUNT, iam_id) == 403
    um.remove_user(ACCOUNT, iam_id)
    assert status(um.get_user_profile, ACCOUNT, iam_id) == 404


def test_list_roles(world):
    pm = client(IamPolicyManagementV1, world, "iam.cloud.ibm.com", world.admin)
    roles = pm.list_roles(account_id=ACCOUNT, service_name="cloud-object-storage").get_result()
    named = {r["display_name"] for k in ("system_roles", "service_roles") for r in roles.get(k, [])}
    assert {"Viewer", "Administrator", "Reader", "Writer"} <= named
    other = client(IamPolicyManagementV1, world, "iam.cloud.ibm.com", world.user)
    with enforcing(world.url):
        assert status(other.list_roles, account_id=ACCOUNT) == 403
    world.policy({})
    with enforcing(world.url):
        assert other.list_roles(account_id=ACCOUNT).get_status_code() == 200
