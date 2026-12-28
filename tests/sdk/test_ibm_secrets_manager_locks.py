# verifies(L2): ibm/secretsmanager: list_secrets_locks, list_secret_locks, create_secret_locks_bulk, delete_secret_locks_bulk
# verifies(L2): ibm/secretsmanager: list_secret_version_locks, create_secret_version_locks_bulk, delete_secret_version_locks_bulk
# verifies(L2): ibm/secretsmanager: create_configuration, list_configurations, get_configuration, update_configuration, delete_configuration
# verifies(L2): ibm/secretsmanager: create_notifications_registration, get_notifications_registration, delete_notifications_registration
import uuid

from ibm_platform_services import ResourceControllerV2
from ibm_secrets_manager_sdk.secrets_manager_v2 import SecretsManagerV2

from test_ibm_users_roles import client, enforcing, status, world  # noqa: F401  (fixture)


def instance(world, plan, name):  # noqa: F811
    c = client(ResourceControllerV2, world, "resource-controller.cloud.ibm.com", world.admin)
    return c.create_resource_instance(name=name, target="us-south", resource_group="default",
                                      resource_plan_id=plan).get_result()


def sm(world, guid, headers):  # noqa: F811
    return client(SecretsManagerV2, world, f"{guid}.us-south.secrets-manager.appdomain.cloud", headers)


def test_locks_and_rotation(world):  # noqa: F811
    guid = instance(world, "secrets-manager-standard", "sm-locks")["guid"]
    c = sm(world, guid, world.admin)
    s = c.create_secret({"secret_type": "username_password", "name": "db", "username": "app",
                         "rotation": {"auto_rotate": True, "interval": 30, "unit": "day"}}).get_result()
    sid = s["id"]
    assert s["next_rotation_date"] > s["created_at"]
    made = c.create_secret_locks_bulk(sid, [{"name": "app", "attributes": {"k": "v"}}]).get_result()
    assert made["versions"][0]["locks"] == ["app"] and made["versions"][0]["version_alias"] == "current"
    assert c.get_secret_metadata(sid).get_result()["locks_total"] == 1
    assert status(c.delete_secret, sid) == 412
    assert [x["name"] for x in c.list_secret_locks(sid).get_result()["locks"]] == ["app"]
    everything = c.list_secrets_locks().get_result()
    assert [x["secret_id"] for x in everything["secrets_locks"]] == [sid]

    # Rotating moves the lock to the previous version, which then blocks the next rotation.
    c.create_secret_version(sid, {}).get_result()
    held = c.list_secret_version_locks(sid, "previous").get_result()["locks"]
    assert [(x["name"], x["secret_version_alias"]) for x in held] == [("app", "previous")]
    assert status(c.create_secret_version, sid, {}) == 412

    c.create_secret_version_locks_bulk(sid, "current", [{"name": "app"}], mode="remove_previous")
    assert c.list_secret_version_locks(sid, "previous").get_result()["locks"] == []
    c.create_secret_version(sid, {})
    c.create_secret_version_locks_bulk(sid, "current", [{"name": "app"}], mode="remove_previous_and_delete")
    assert c.get_secret_version(sid, "previous").get_result().get("payload_available") is False
    assert status(c.create_secret_locks_bulk, sid, [{"name": "x"}], mode="nonsense") == 400

    other = sm(world, guid, world.user)
    with enforcing(world.url):
        assert status(other.delete_secret_locks_bulk, sid) == 403

    c.delete_secret_version_locks_bulk(sid, "current", name=["app"])
    c.delete_secret_locks_bulk(sid)
    assert c.get_secret_metadata(sid).get_result()["locks_total"] == 0
    c.delete_secret(sid)


def test_configurations_and_notifications(world):  # noqa: F811
    guid = instance(world, "secrets-manager-standard", "sm-conf")["guid"]
    c = sm(world, guid, world.admin)
    made = c.create_configuration({"config_type": "iam_credentials_configuration", "name": "iam",
                                   "api_key": "k" * 44}).get_result()
    assert made["secret_type"] == "iam_credentials"
    listed = c.list_configurations(secret_types=["iam_credentials"]).get_result()
    assert [x["name"] for x in listed["configurations"]] == ["iam"]
    assert "api_key" not in listed["configurations"][0]
    assert c.get_configuration("iam").get_result()["config_type"] == "iam_credentials_configuration"
    c.update_configuration("iam", {"api_key": "z" * 44, "disabled": True})
    assert c.get_configuration("iam").get_result()["disabled"] is True
    assert status(c.create_configuration, {"config_type": "iam_credentials_configuration", "name": "iam",
                                           "api_key": "k" * 44}) == 409
    c.delete_configuration("iam")
    assert status(c.get_configuration, "iam") == 404

    en = instance(world, "event-notifications-standard", "en")
    assert status(c.create_notifications_registration, "crn:v1:bluemix:public:event-notifications:us-south:a/x:%s::"
                  % uuid.uuid4(), "sm") == 404
    reg = c.create_notifications_registration(en["crn"], "sm").get_result()
    assert reg["event_notifications_instance_crn"] == en["crn"]
    assert c.get_notifications_registration().get_result() == reg
    other = sm(world, guid, world.user)
    with enforcing(world.url):
        assert status(other.delete_notifications_registration) == 403
    c.delete_notifications_registration()
    assert status(c.get_notifications_registration) == 404
