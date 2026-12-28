# verifies(L2): ibm/eventnotifications: create_template, list_templates, get_template, replace_template, delete_template
# verifies(L2): ibm/eventnotifications: create_integration, list_integrations, get_integration, replace_integration
# verifies(L2): ibm/eventnotifications: create_smtp_configuration, list_smtp_configurations, get_smtp_configuration, update_smtp_configuration, delete_smtp_configuration
# verifies(L2): ibm/eventnotifications: create_smtp_user, list_smtp_users, get_smtp_user, update_smtp_user, delete_smtp_user
import base64

from ibm_eventnotifications.event_notifications_v1 import EventNotificationsV1
from ibm_platform_services import ResourceControllerV2

from test_ibm_users_roles import client, enforcing, status, world  # noqa: F401  (fixture)


def notifications(world, headers):  # noqa: F811
    c = client(EventNotificationsV1, world, "us-south.event-notifications.cloud.ibm.com", headers)
    c.set_service_url(f"{world.url}/event-notifications")
    return c


def test_templates_integrations_and_smtp(world):  # noqa: F811
    rc = client(ResourceControllerV2, world, "resource-controller.cloud.ibm.com", world.admin)
    guid = rc.create_resource_instance(name="en-x", target="us-south", resource_group="default",
                                       resource_plan_id="event-notifications-standard").get_result()["guid"]
    en = notifications(world, world.admin)
    body = base64.b64encode(b"<p>hi</p>").decode()
    made = en.create_template(guid, "mail", "smtp_custom.notification",
                              {"body": body, "subject": "hi"}).get_result()
    assert status(en.create_template, guid, "mail", "slack.notification", {"body": body}) == 409
    assert status(en.create_template, guid, "other", "smtp_custom.notification", {"body": body}) == 400
    en.replace_template(guid, made["id"], name="renamed", type="smtp_custom.notification",
                        params={"body": body, "subject": "s"})
    assert en.get_template(guid, made["id"]).get_result()["name"] == "renamed"
    assert en.list_templates(guid, search="ren").get_result()["total_count"] == 1
    en.delete_template(guid, made["id"])
    assert status(en.get_template, guid, made["id"]) == 404

    meta = {"endpoint": "https://private.us-south.kms.cloud.ibm.com", "crn": "crn:v1:bluemix:public:kms::::",
            "root_key_id": "k1"}
    kms = en.create_integration(guid, "kms", meta).get_result()
    en.replace_integration(guid, kms["id"], "kms", dict(meta, root_key_id="k2"))
    assert en.get_integration(guid, kms["id"]).get_result()["metadata"]["root_key_id"] == "k2"
    assert en.list_integrations(guid).get_result()["total_count"] == 1

    smtp = en.create_smtp_configuration(guid, "mailer", domain="mail.example.com").get_result()
    assert smtp["config"]["spf"]["verification"] == "PENDING"
    en.update_smtp_configuration(guid, smtp["id"], description="d")
    assert en.get_smtp_configuration(guid, smtp["id"]).get_result()["description"] == "d"
    assert en.list_smtp_configurations(guid).get_result()["total_count"] == 1
    user = en.create_smtp_user(guid, smtp["id"], description="app").get_result()
    assert user["password"] and user["username"]
    got = en.get_smtp_user(guid, smtp["id"], user["id"]).get_result()
    assert "password" not in got and got["domain"] == "mail.example.com"
    en.update_smtp_user(guid, smtp["id"], user["id"], description="changed")
    assert [u["description"] for u in en.list_smtp_users(guid, smtp["id"]).get_result()["users"]] == ["changed"]
    with enforcing(world.url):
        assert status(notifications(world, world.user).delete_smtp_configuration, guid, smtp["id"]) == 403
    en.delete_smtp_user(guid, smtp["id"], user["id"])
    assert status(en.get_smtp_user, guid, smtp["id"], user["id"]) == 404
    en.delete_smtp_configuration(guid, smtp["id"])
    assert status(en.list_smtp_users, guid, smtp["id"]) == 404
