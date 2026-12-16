# verifies(L2): ibm/iampolicymanagement: create_v2_policy, list_v2_policies, get_v2_policy, replace_v2_policy, delete_v2_policy
import pytest
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import IamPolicyManagementV1
from ibm_platform_services.iam_policy_management_v1 import (
    Control, Grant, Roles, V2PolicyResource, V2PolicyResourceAttribute,
    V2PolicyRuleRuleAttribute, V2PolicySubject, V2PolicySubjectAttribute)

from conftest import start

ACCOUNT = "6d636c65000000000000000000000000"
VIEWER = "crn:v1:bluemix:public:iam::::role:Viewer"
EDITOR = "crn:v1:bluemix:public:iam::::role:Editor"


@pytest.fixture(scope="module")
def mcle_ibm():
    yield from start()


def _pm(url):
    s = IamPolicyManagementV1(authenticator=IAMAuthenticator("admin-key", url=url))
    s.set_service_url(url)
    s.set_default_headers({"Host": "iam.cloud.ibm.com"})
    return s


def _args(role, service, subject="IBMid-abc"):
    return dict(
        control=Control(grant=Grant(roles=[Roles(role_id=role)])),
        type="access",
        subject=V2PolicySubject(attributes=[V2PolicySubjectAttribute(key="iam_id", operator="stringEquals", value=subject)]),
        resource=V2PolicyResource(attributes=[
            V2PolicyResourceAttribute(key="accountId", operator="stringEquals", value=ACCOUNT),
            V2PolicyResourceAttribute(key="serviceName", operator="stringEquals", value=service)]))


def test_v2_policy_lifecycle(mcle_ibm):
    pm = _pm(mcle_ibm)
    p = pm.create_v2_policy(description="read", **_args(VIEWER, "cos-v2")).get_result()
    assert p["state"] == "active" and p["control"]["grant"]["roles"][0]["role_id"] == VIEWER
    assert "/v2/policies/" in p["href"]

    got = pm.get_v2_policy(id=p["id"])
    assert got.get_result()["resource"]["attributes"][1]["value"] == "cos-v2"
    assert got.get_headers().get("ETag")

    listed = pm.list_v2_policies(account_id=ACCOUNT).get_result()["policies"]
    assert p["id"] in [x["id"] for x in listed]

    r = pm.replace_v2_policy(id=p["id"], if_match=got.get_headers()["ETag"], description="write",
                             **_args(EDITOR, "cos-v2")).get_result()
    assert r["id"] == p["id"] and r["description"] == "write"
    assert pm.get_v2_policy(id=p["id"]).get_result()["control"]["grant"]["roles"][0]["role_id"] == EDITOR

    assert pm.delete_v2_policy(id=p["id"]).get_status_code() == 204
    with pytest.raises(ApiException) as e:
        pm.get_v2_policy(id=p["id"])
    assert e.value.code == 404
    assert p["id"] not in [x["id"] for x in pm.list_v2_policies(account_id=ACCOUNT).get_result()["policies"]]


def test_v2_policy_rule(mcle_ibm):
    pm = _pm(mcle_ibm)
    rule = V2PolicyRuleRuleAttribute(key="{{environment.attributes.day_of_week}}", operator="dayOfWeekAnyOf", value=[1, 2, 3])
    p = pm.create_v2_policy(rule=rule, pattern="time-based-conditions:weekly:custom-hours",
                            **_args(VIEWER, "kms")).get_result()
    assert p["pattern"] == "time-based-conditions:weekly:custom-hours"
    assert p["rule"]["operator"] == "dayOfWeekAnyOf"
    assert pm.get_v2_policy(id=p["id"]).get_result()["rule"]["value"] == [1, 2, 3]
    pm.delete_v2_policy(id=p["id"])
