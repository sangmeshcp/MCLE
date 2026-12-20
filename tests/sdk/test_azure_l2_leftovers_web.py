# verifies(L2): azure/web: WebApps_DeleteSwiftVirtualNetwork
import uuid

import pytest
from azure.core.exceptions import ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.web import WebSiteManagementClient

SUB = "00000000-0000-0000-0000-000000000000"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def web(mcle):
    return WebSiteManagementClient(_UnusedCredential(), SUB, base_url=mcle, authentication_policy=_Bearer())


def test_delete_swift_virtual_network(web):
    rg = "rg" + uuid.uuid4().hex[:8]
    name = "app" + uuid.uuid4().hex[:8]
    web.web_apps.begin_create_or_update(rg, name, {"location": "eastus", "kind": "app,linux"}).result()

    assert web.web_apps.delete_swift_virtual_network(rg, name) is None
    assert web.web_apps.delete_swift_virtual_network(rg, name) is None
    assert web.web_apps.get(rg, name).name == name


def test_delete_swift_virtual_network_missing_app(web):
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.delete_swift_virtual_network("rg" + uuid.uuid4().hex[:8], "no-such-app")
