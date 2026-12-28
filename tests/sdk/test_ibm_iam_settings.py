# verifies(L2): ibm/iamidentity: get_account_settings, update_account_settings, create_link, list_links, get_link, delete_link
# verifies(L2): ibm/iampolicymanagement: create_role, get_role, replace_role, delete_role
import requests
from ibm_platform_services import IamIdentityV1, IamPolicyManagementV1
from ibm_platform_services.iam_identity_v1 import CreateProfileLinkRequestLink

from test_ibm_users_roles import ACCOUNT, client, enforcing, status, world  # noqa: F401  (fixture)


def iam(world, headers):  # noqa: F811
    return client(IamIdentityV1, world, "iam.cloud.ibm.com", headers)


def test_account_settings_and_links(world):  # noqa: F811
    c = iam(world, world.admin)
    got = c.get_account_settings(ACCOUNT).get_result()
    assert got["mfa"] == "NONE"
    changed = c.update_account_settings(got["entity_tag"], ACCOUNT, mfa="TOTP",
                                        session_expiration_in_seconds="3600").get_result()
    assert changed["mfa"] == "TOTP" and changed["entity_tag"] != got["entity_tag"]
    assert status(c.update_account_settings, got["entity_tag"], ACCOUNT, mfa="NONE") == 412
    with enforcing(world.url):
        assert status(iam(world, world.user).update_account_settings, "*", ACCOUNT, mfa="NONE") == 403

    profile = c.create_profile(name="linked", account_id=ACCOUNT).get_result()["id"]
    target = CreateProfileLinkRequestLink(crn="crn:v1:bluemix:public:containers-kubernetes:us-south:a/x:c1::",
                                          namespace="default", name="sa")
    link = c.create_link(profile, "IKS_SA", target, name="l").get_result()
    assert status(c.create_link, profile, "IKS_SA", target) == 409
    assert c.get_link(profile, link["id"]).get_result()["link"]["name"] == "sa"
    assert [x["id"] for x in c.list_links(profile).get_result()["links"]] == [link["id"]]
    with enforcing(world.url):
        assert status(iam(world, world.user).delete_link, profile, link["id"]) == 403
    c.delete_link(profile, link["id"])
    assert status(c.get_link, profile, link["id"]) == 404


def test_custom_roles_grant_their_actions(world):  # noqa: F811
    pm = client(IamPolicyManagementV1, world, "iam.cloud.ibm.com", world.admin)
    role = pm.create_role("Key maker", ["kms.secrets.create"], "KeyMaker", ACCOUNT, "kms").get_result()
    assert role["crn"].endswith("::customRole:KeyMaker")
    assert status(pm.create_role, "Again", ["kms.secrets.create"], "KeyMaker", ACCOUNT, "kms") == 409
    assert status(pm.create_role, "bad", [], "Empty", ACCOUNT, "kms") == 400
    listed = pm.list_roles(account_id=ACCOUNT, service_name="kms").get_result()["custom_roles"]
    assert [r["name"] for r in listed] == ["KeyMaker"]
    pm.replace_role(role["id"], "1", "Renamed", ["kms.secrets.create"])
    assert pm.get_role(role["id"]).get_result()["display_name"] == "Renamed"
    def keys():
        return requests.post(f"{world.url}/api/v2/keys", headers={
            **world.user, "Host": "us-south.kms.cloud.ibm.com", "bluemix-instance": guid}, json={
            "metadata": {"collectionType": "application/vnd.ibm.kms.key+json", "collectionTotal": 1},
            "resources": [{"name": "k", "type": "application/vnd.ibm.kms.key+json"}]}).status_code

    guid = world.instance("kms-role", "kms-tiered-pricing", group="default")["guid"]
    with enforcing(world.url):
        assert keys() == 403
    requests.post(f"{world.url}/v1/policies", headers=world.admin, json={
        "type": "access", "subjects": [{"attributes": [{"name": "iam_id", "value": world.me}]}],
        "roles": [{"role_id": role["crn"]}],
        "resources": [{"attributes": [{"name": "accountId", "value": ACCOUNT},
                                      {"name": "serviceName", "value": "kms"}]}]}).raise_for_status()
    with enforcing(world.url):
        assert keys() == 201
        other = client(IamPolicyManagementV1, world, "iam.cloud.ibm.com", world.user)
        assert status(other.delete_role, role["id"]) == 403
    pm.delete_role(role["id"])
    assert status(pm.get_role, role["id"]) == 404
