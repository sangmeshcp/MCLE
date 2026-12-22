# verifies(L2): azure/communication: CommunicationServices_CreateOrUpdate, CommunicationServices_Get
# verifies(L2): azure/communication: CommunicationServices_Update, CommunicationServices_Delete
# verifies(L2): azure/communication: CommunicationServices_ListBySubscription, CommunicationServices_ListByResourceGroup
# verifies(L2): azure/communication: CommunicationServices_ListKeys, CommunicationServices_RegenerateKey, CommunicationServices_CheckNameAvailability
# verifies(L2): azure/communication: EmailServices_CreateOrUpdate, EmailServices_Get, EmailServices_Update, EmailServices_Delete
# verifies(L2): azure/communication: EmailServices_ListBySubscription, EmailServices_ListByResourceGroup
# verifies(L2): azure/communication: Domains_CreateOrUpdate, Domains_Get, Domains_Update, Domains_Delete, Domains_ListByEmailServiceResource
# verifies(L2): azure/emaildata: Email_Send, Email_GetSendResult
import base64
import json
import urllib.error
import urllib.request

import pytest
from azure.communication.email import EmailClient
from azure.core.exceptions import HttpResponseError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.communication import CommunicationServiceManagementClient

SUB = "00000000-0000-0000-0000-000000000000"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


def mailbox(url):
    return json.load(urllib.request.urlopen(f"{url}/_mcle/mailbox?cloud=azure"))


@pytest.fixture
def mgmt(mcle):
    return CommunicationServiceManagementClient(_UnusedCredential(), SUB, base_url=mcle,
                                                authentication_policy=_Bearer())


def test_resources(mcle, mgmt):
    services = mgmt.communication_services
    service = services.begin_create_or_update("rg", "acs-one", {"location": "global",
                                              "properties": {"dataLocation": "Europe"}}).result()
    assert service.data_location == "Europe" and service.provisioning_state == "Succeeded"
    assert services.get("rg", "acs-one").name == "acs-one"
    assert services.update("rg", "acs-one", {"tags": {"a": "1"}}).tags == {"a": "1"}
    assert "acs-one" in [s.name for s in services.list_by_subscription()]
    assert "acs-one" in [s.name for s in services.list_by_resource_group("rg")]
    assert not services.check_name_availability({"name": "acs-one", "type": "x"}).name_available
    keys = services.list_keys("rg", "acs-one")
    assert keys.primary_connection_string.startswith("endpoint=https://acs-one.communication.azure.com/;accesskey=")
    assert services.regenerate_key("rg", "acs-one", {"keyType": "Primary"}).primary_key

    email = mgmt.email_services
    email.begin_create_or_update("rg", "mail-one", {"location": "global",
                                 "properties": {"dataLocation": "Europe"}}).result()
    assert email.get("rg", "mail-one").name == "mail-one"
    email.begin_update("rg", "mail-one", {"tags": {"b": "2"}}).result()
    assert "mail-one" in [s.name for s in email.list_by_subscription()]
    assert "mail-one" in [s.name for s in email.list_by_resource_group("rg")]

    domains = mgmt.domains
    managed = domains.begin_create_or_update("rg", "mail-one", "AzureManagedDomain", {
        "location": "global", "properties": {"domainManagement": "AzureManaged"}}).result()
    assert managed.from_sender_domain.endswith(".azurecomm.net")
    custom = domains.begin_create_or_update("rg", "mail-one", "corp.example", {
        "location": "global", "properties": {"domainManagement": "CustomerManaged"}}).result()
    assert custom.from_sender_domain == "corp.example"
    assert domains.get("rg", "mail-one", "corp.example").verification_states.domain.status == "Verified"
    domains.begin_update("rg", "mail-one", "corp.example", {"tags": {"c": "3"}}).result()
    assert len(list(domains.list_by_email_service_resource("rg", "mail-one"))) == 2
    with pytest.raises(HttpResponseError) as e:
        domains.begin_create_or_update("rg", "nope", "x.example", {"location": "global", "properties": {
            "domainManagement": "CustomerManaged"}}).result()
    assert e.value.status_code == 404
    request = urllib.request.Request(
        f"{mcle}/subscriptions/{SUB}/resourceGroups/rg/providers/Microsoft.Communication/emailServices/mail-one"
        "/domains/bad.example?api-version=2025-05-01", method="PUT", data=b'{"properties": "x"}',
        headers={"content-type": "application/json", "authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."})
    with pytest.raises(urllib.error.HTTPError) as bad:
        urllib.request.urlopen(request)
    assert bad.value.code == 400
    domains.begin_delete("rg", "mail-one", "corp.example").result()
    domains.begin_delete("rg", "mail-one", "AzureManagedDomain").result()
    email.begin_delete("rg", "mail-one").result()
    services.begin_delete("rg", "acs-one").result()
    with pytest.raises(HttpResponseError):
        services.get("rg", "acs-one")


def test_send(mcle, mcle_https, mgmt):
    url, bundle = mcle_https
    key = base64.b64encode(b"not a real key").decode()
    client = EmailClient.from_connection_string(f"endpoint={url}/;accesskey={key}", connection_verify=bundle)
    message = {
        "senderAddress": "DoNotReply@send.example",
        "content": {"subject": "Welcome", "plainText": "hello", "html": "<p>hello</p>"},
        "recipients": {"to": [{"address": "a@x.io", "displayName": "A"}], "bcc": [{"address": "b@x.io"}]},
        "replyTo": [{"address": "help@send.example"}],
        "headers": {"X-App": "one"},
        "attachments": [{"name": "a.txt", "contentType": "text/plain",
                         "contentInBase64": base64.b64encode(b"hi").decode()}],
    }
    with pytest.raises(HttpResponseError) as e:
        client.begin_send(message)
    assert e.value.error.code == "DomainNotLinked"

    mgmt.email_services.begin_create_or_update("rg", "mail-two", {"location": "global", "properties": {
        "dataLocation": "Europe"}}).result()
    mgmt.domains.begin_create_or_update("rg", "mail-two", "send.example", {
        "location": "global", "properties": {"domainManagement": "CustomerManaged"}}).result()
    result = client.begin_send(message).result()
    assert result["status"] == "Succeeded"
    (row,) = [r for r in mailbox(mcle) if r["id"] == result["id"]]
    assert (row["channel"], row["service"], row["from"]) == ("email", "emaildata", "DoNotReply@send.example")
    assert (row["to"], row["bcc"]) == (['"A" <a@x.io>'], ["b@x.io"])
    assert (row["subject"], row["text"], row["html"]) == ("Welcome", "hello", "<p>hello</p>")
    assert row["attachments"][0]["filename"] == "a.txt" and row["attachments"][0]["size"] == 2
    assert key not in json.dumps(row)

    bad = {**message, "recipients": {"to": [{"address": "a@x.io\r\nBcc: e@x.io"}]}}
    with pytest.raises(HttpResponseError) as e:
        client.begin_send(bad)
    assert e.value.status_code == 400
