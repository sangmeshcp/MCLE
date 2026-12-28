# verifies(L2): ibm/codeengine: create_config_map, list_config_maps, get_config_map, replace_config_map, delete_config_map
# verifies(L2): ibm/codeengine: create_secret, list_secrets, get_secret, replace_secret, delete_secret
# verifies(L2): ibm/iamaccessgroups: add_access_group_rule, list_access_group_rules, get_access_group_rule, replace_access_group_rule, remove_access_group_rule
# verifies(L2): ibm/iamidentity: create_claim_rule, list_claim_rules, get_claim_rule, update_claim_rule, delete_claim_rule
# verifies(L2): ibm/iamidentity: update_api_key, lock_api_key, unlock_api_key, lock_service_id, unlock_service_id
import pytest
from ibm_code_engine_sdk.code_engine_v2 import CodeEngineV2
from ibm_platform_services import IamAccessGroupsV2, IamIdentityV1
from ibm_platform_services.iam_access_groups_v2 import RuleConditions
from ibm_platform_services.iam_identity_v1 import ProfileClaimRuleConditions

from test_ibm_users_roles import ACCOUNT, client, enforcing, status, world  # noqa: F401  (fixture)

CE = "api.us-south.codeengine.cloud.ibm.com"


def test_config_maps_and_secrets(world):  # noqa: F811
    def code_engine(headers):
        c = client(CodeEngineV2, world, CE, headers)
        c.set_service_url(f"{world.url}/v2")
        return c

    ce = code_engine(world.admin)
    project = ce.create_project(name="stores").get_result()["id"]
    for create, get, listed, replace, delete, key, extra in [
        (ce.create_config_map, ce.get_config_map, ce.list_config_maps, ce.replace_config_map,
         ce.delete_config_map, "config_maps", {}),
        (ce.create_secret, ce.get_secret, ce.list_secrets, ce.replace_secret,
         ce.delete_secret, "secrets", {"format": "generic"}),
    ]:
        made = create(project, name="settings", data={"a": "1"}, **extra).get_result()
        assert made["data"] == {"a": "1"}
        assert status(create, project, name="settings", data={}, **extra) == 409
        assert [x["name"] for x in listed(project).get_result()[key]] == ["settings"]
        tag = made["entity_tag"]
        assert status(replace, project, "settings", if_match="stale", data={"a": "2"}, **extra) == 412
        replace(project, "settings", if_match=tag, data={"a": "2"}, **extra)
        assert get(project, "settings").get_result()["data"] == {"a": "2"}
        other = code_engine(world.user)
        with enforcing(world.url):
            assert status(getattr(other, delete.__name__), project, "settings") == 403
        delete(project, "settings")
        assert status(get, project, "settings") == 404
    assert status(ce.create_secret, project, name="basic", format="basic_auth", data={"username": "u"}) == 400
    assert status(ce.create_secret, project, name="bound", format="service_access") == 400


def test_dynamic_rules(world):  # noqa: F811
    ag = client(IamAccessGroupsV2, world, "iam.cloud.ibm.com", world.admin)
    group = ag.create_access_group(account_id=ACCOUNT, name="dyn").get_result()["id"]
    cond = [RuleConditions(claim="blueGroups", operator="CONTAINS", value='"admins"')]
    rule = ag.add_access_group_rule(group, expiration=12, realm_name="https://idp.example.com",
                                    conditions=cond, name="r1").get_result()
    assert status(ag.add_access_group_rule, group, expiration=99, realm_name="x", conditions=cond) == 400
    assert [r["id"] for r in ag.list_access_group_rules(group).get_result()["rules"]] == [rule["id"]]
    ag.replace_access_group_rule(group, rule["id"], if_match="1", expiration=2,
                                 realm_name="https://idp.example.com", conditions=cond, name="r2")
    assert ag.get_access_group_rule(group, rule["id"]).get_result()["name"] == "r2"
    other = client(IamAccessGroupsV2, world, "iam.cloud.ibm.com", world.user)
    with enforcing(world.url):
        assert status(other.remove_access_group_rule, group, rule["id"]) == 403
    ag.remove_access_group_rule(group, rule["id"])
    assert status(ag.get_access_group_rule, group, rule["id"]) == 404


def test_locks(world):  # noqa: F811
    iam = client(IamIdentityV1, world, "iam.cloud.ibm.com", world.admin)
    sid = iam.create_service_id(account_id=ACCOUNT, name="locked").get_result()
    key = iam.create_api_key(name="k", iam_id=sid["iam_id"], account_id=ACCOUNT).get_result()
    iam.update_api_key(key["id"], if_match="1-mcle", name="renamed")
    iam.lock_api_key(key["id"])
    iam.lock_service_id(sid["id"])
    assert iam.get_api_key(key["id"]).get_result()["locked"]
    assert status(iam.delete_api_key, key["id"]) == 409
    assert status(iam.update_api_key, key["id"], if_match="1-mcle", name="x") == 409
    assert status(iam.delete_service_id, sid["id"]) == 409
    other = client(IamIdentityV1, world, "iam.cloud.ibm.com", world.user)
    with enforcing(world.url):
        assert status(other.unlock_api_key, key["id"]) == 403
    iam.unlock_api_key(key["id"])
    iam.unlock_service_id(sid["id"])
    iam.delete_api_key(key["id"])
    iam.delete_service_id(sid["id"])


def test_claim_rules(world):  # noqa: F811
    iam = client(IamIdentityV1, world, "iam.cloud.ibm.com", world.admin)
    profile = iam.create_profile(name="p", account_id=ACCOUNT).get_result()["id"]
    cond = [ProfileClaimRuleConditions(claim="groups", operator="CONTAINS", value='"ops"')]
    rule = iam.create_claim_rule(profile, type="Profile-SAML", conditions=cond,
                                 realm_name="https://idp.example.com", name="r").get_result()
    assert status(iam.create_claim_rule, profile, type="Profile-CR", conditions=cond) == 400
    assert [r["id"] for r in iam.list_claim_rules(profile).get_result()["rules"]] == [rule["id"]]
    iam.update_claim_rule(profile, rule["id"], if_match="1-mcle", type="Profile-CR",
                          conditions=cond, cr_type="IKS_SA", name="r2")
    assert iam.get_claim_rule(profile, rule["id"]).get_result()["cr_type"] == "IKS_SA"
    other = client(IamIdentityV1, world, "iam.cloud.ibm.com", world.user)
    with enforcing(world.url):
        assert status(other.delete_claim_rule, profile, rule["id"]) == 403
    iam.delete_claim_rule(profile, rule["id"])
    assert status(iam.get_claim_rule, profile, rule["id"]) == 404
