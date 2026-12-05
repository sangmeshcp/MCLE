# verifies(L2): ibm/iamidentity: create_service_id, list_service_ids, get_service_id, update_service_id, delete_service_id
# verifies(L2): ibm/iamidentity: create_api_key, list_api_keys, get_api_key, delete_api_key
# verifies(L2): ibm/iamidentity: create_profile, list_profiles, get_profile, update_profile, delete_profile
# verifies(L2): ibm/iamaccessgroups: create_access_group, list_access_groups, get_access_group, update_access_group, delete_access_group
# verifies(L2): ibm/iamaccessgroups: add_members_to_access_group, list_access_group_members, is_member_of_access_group, remove_member_from_access_group
# verifies(L2): ibm/iampolicymanagement: create_policy, list_policies, get_policy, replace_policy, delete_policy
import pytest
import requests
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import IamAccessGroupsV2, IamIdentityV1, IamPolicyManagementV1, ResourceControllerV2
from ibm_platform_services.iam_access_groups_v2 import AddGroupMembersRequestMembersItem
from ibm_platform_services.iam_policy_management_v1 import (PolicyResource, PolicyRole, PolicySubject,
                                                            ResourceAttribute, SubjectAttribute)

from conftest import start

ACCOUNT = "6d636c65000000000000000000000000"


def svc(cls, url, key="admin-key"):
    s = cls(authenticator=IAMAuthenticator(key, url=url))
    s.set_service_url(url)
    return s


@pytest.fixture(scope="module")
def mcle_ibm():
    yield from start()


def test_identity_groups_policies_and_evaluation(mcle_ibm):
    idn = svc(IamIdentityV1, mcle_ibm)
    sid = idn.create_service_id(account_id=ACCOUNT, name="ci", description="d").get_result()
    assert sid["id"].startswith("ServiceId-") and sid["iam_id"] == f"iam-{sid['id']}"
    assert idn.update_service_id(id=sid["id"], if_match="*", description="d2").get_result()["description"] == "d2"
    assert [s["name"] for s in idn.list_service_ids(account_id=ACCOUNT).get_result()["serviceids"]] == ["ci"]
    key = idn.create_api_key(name="k", iam_id=sid["iam_id"], account_id=ACCOUNT).get_result()
    assert key["apikey"] and "apikey" not in idn.get_api_key(id=key["id"]).get_result()
    assert len(idn.list_api_keys(account_id=ACCOUNT, iam_id=sid["iam_id"]).get_result()["apikeys"]) == 1
    prof = idn.create_profile(name="runner", account_id=ACCOUNT).get_result()
    assert prof["iam_id"] == f"iam-{prof['id']}"
    assert idn.update_profile(profile_id=prof["id"], if_match="*", description="p").get_result()["description"] == "p"
    assert idn.get_profile(profile_id=prof["id"]).get_result()["name"] == "runner"
    assert len(idn.list_profiles(account_id=ACCOUNT).get_result()["profiles"]) == 1

    ag = svc(IamAccessGroupsV2, mcle_ibm)
    g = ag.create_access_group(account_id=ACCOUNT, name="viewers").get_result()
    assert g["id"].startswith("AccessGroupId-")
    ag.update_access_group(access_group_id=g["id"], if_match="*", description="read only")
    assert ag.get_access_group(access_group_id=g["id"]).get_result()["description"] == "read only"
    assert [x["name"] for x in ag.list_access_groups(account_id=ACCOUNT).get_result()["groups"]] == ["viewers"]
    ag.add_members_to_access_group(access_group_id=g["id"], members=[AddGroupMembersRequestMembersItem(iam_id=sid["iam_id"], type="service")])
    assert ag.is_member_of_access_group(access_group_id=g["id"], iam_id=sid["iam_id"]).get_status_code() == 204
    assert [m["iam_id"] for m in ag.list_access_group_members(access_group_id=g["id"]).get_result()["members"]] == [sid["iam_id"]]

    pm = svc(IamPolicyManagementV1, mcle_ibm)
    pol = pm.create_policy(
        type="access",
        subjects=[PolicySubject(attributes=[SubjectAttribute(name="access_group_id", value=g["id"])])],
        roles=[PolicyRole(role_id="crn:v1:bluemix:public:iam::::role:Viewer")],
        resources=[PolicyResource(attributes=[ResourceAttribute(name="accountId", value=ACCOUNT),
                                              ResourceAttribute(name="serviceName", value="resource-controller")])]).get_result()
    assert pol["roles"][0]["display_name"] == "Viewer" and pol["state"] == "active"
    assert len(pm.list_policies(account_id=ACCOUNT).get_result()["policies"]) == 1

    # The service ID's API key authenticates as the service ID; Viewer allows reads only.
    rc = svc(ResourceControllerV2, mcle_ibm, key["apikey"])
    explain = lambda r: requests.get(f"{mcle_ibm}/_mcle/iam/explain", params={"request_id": r.get_headers()["x-request-id"]}).json()["outcome"]
    created = rc.create_resource_instance(name="i", target="us-south", resource_group="rg", resource_plan_id="p")
    out = explain(created)
    assert out["label"] == "would-deny" and sid["iam_id"] in out["decision"]["reason"]
    requests.post(f"{mcle_ibm}/_mcle/iam/mode", json={"mode": "enforce"})
    try:
        with pytest.raises(ApiException) as e:
            rc.create_resource_instance(name="k", target="us-south", resource_group="rg", resource_plan_id="p")
    finally:
        requests.post(f"{mcle_ibm}/_mcle/iam/mode", json={"mode": "audit"})
    assert e.value.status_code == 403 and e.value.message == "You are not authorized to perform this action."
    assert explain(rc.list_resource_instances())["label"] == "allow"
    pm.replace_policy(policy_id=pol["id"], if_match="*", type="access", subjects=pol["subjects"],
                      roles=[PolicyRole(role_id="crn:v1:bluemix:public:iam::::role:Editor")], resources=pol["resources"])
    assert pm.get_policy(policy_id=pol["id"]).get_result()["roles"][0]["display_name"] == "Editor"
    assert explain(rc.create_resource_instance(name="j", target="us-south", resource_group="rg", resource_plan_id="p"))["label"] == "allow"

    pm.delete_policy(policy_id=pol["id"])
    with pytest.raises(ApiException) as e:
        ag.delete_access_group(access_group_id=g["id"])
    assert e.value.status_code == 409
    ag.remove_member_from_access_group(access_group_id=g["id"], iam_id=sid["iam_id"])
    ag.delete_access_group(access_group_id=g["id"])
    idn.delete_api_key(id=key["id"])
    idn.delete_profile(profile_id=prof["id"])
    idn.delete_service_id(id=sid["id"])
    with pytest.raises(ApiException) as e:
        idn.get_service_id(id=sid["id"])
    assert e.value.status_code == 404
