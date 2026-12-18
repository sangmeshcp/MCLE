# verifies(L2): azure/cognitiveservices: Accounts_Create, Accounts_Get, Accounts_Update, Accounts_Delete, Accounts_ListByResourceGroup
# verifies(L2): azure/cognitiveservices: Accounts_ListKeys, Accounts_RegenerateKey
# verifies(L2): azure/cognitiveservices: DeletedAccounts_Get, DeletedAccounts_Purge, DeletedAccounts_List
import inspect

import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.cognitiveservices import CognitiveServicesManagementClient
from azure.mgmt.cognitiveservices.models import Account, AccountProperties, RegenerateKeyParameters, Sku
from azure.mgmt.resource.resources import ResourceManagementClient

SUB = "00000000-0000-0000-0000-000000000000"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def cs(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    rm = ResourceManagementClient(_UnusedCredential(), SUB, **kw)
    for rg in ("rg-cs", "rg-cs2"):
        rm.resource_groups.create_or_update(rg, {"location": "eastus"})
    return CognitiveServicesManagementClient(_UnusedCredential(), SUB, **kw)


def _account(**kw):
    return Account(
        location="eastus", kind="OpenAI", sku=Sku(name="S0"),
        properties=AccountProperties(custom_sub_domain_name=kw.pop("sub", None)), tags={"env": "dev"}, **kw)


def test_account_lifecycle(cs):
    a = cs.accounts.begin_create("rg-cs", "acct1", _account(sub="acct1")).result()
    assert a.name == "acct1" and a.kind == "OpenAI" and a.sku.name == "S0"
    assert a.properties.provisioning_state == "Succeeded"
    assert a.properties.endpoint.startswith("https://acct1.")
    assert a.id.endswith("/resourceGroups/rg-cs/providers/Microsoft.CognitiveServices/accounts/acct1")

    got = cs.accounts.get("rg-cs", "acct1")
    assert got.tags == {"env": "dev"} and got.properties.endpoint == a.properties.endpoint

    upd = cs.accounts.begin_update("rg-cs", "acct1", Account(tags={"env": "prod", "x": "1"})).result()
    assert upd.tags == {"env": "prod", "x": "1"}
    assert cs.accounts.get("rg-cs", "acct1").kind == "OpenAI"

    cs.accounts.begin_create("rg-cs", "acct2", _account()).result()
    cs.accounts.begin_create("rg-cs2", "other", _account()).result()
    assert sorted(x.name for x in cs.accounts.list_by_resource_group("rg-cs")) == ["acct1", "acct2"]
    assert [x.name for x in cs.accounts.list_by_resource_group("rg-cs2")] == ["other"]

    with pytest.raises(ResourceNotFoundError):
        cs.accounts.get("rg-cs", "missing")
    with pytest.raises(ResourceNotFoundError):
        cs.accounts.begin_update("rg-cs", "missing", Account(tags={"a": "b"})).result()

    cs.accounts.begin_delete("rg-cs", "acct2").result()
    with pytest.raises(ResourceNotFoundError):
        cs.accounts.get("rg-cs", "acct2")
    assert [x.name for x in cs.accounts.list_by_resource_group("rg-cs")] == ["acct1"]


def _regen(cs, name, key):
    # the floor SDK takes the key name positionally, newer releases take a body model
    if "key_name" in inspect.signature(cs.accounts.regenerate_key).parameters:
        return cs.accounts.regenerate_key("rg-cs", name, key)
    return cs.accounts.regenerate_key("rg-cs", name, RegenerateKeyParameters(key_name=key))


def test_account_keys(cs):
    cs.accounts.begin_create("rg-cs", "k1", _account()).result()
    keys = cs.accounts.list_keys("rg-cs", "k1")
    assert keys.key1 and keys.key2 and keys.key1 != keys.key2
    assert cs.accounts.list_keys("rg-cs", "k1").key1 == keys.key1

    regen = _regen(cs, "k1", "Key1")
    assert regen.key1 != keys.key1 and regen.key2 == keys.key2
    assert cs.accounts.list_keys("rg-cs", "k1").key1 == regen.key1
    regen2 = _regen(cs, "k1", "Key2")
    assert regen2.key2 != keys.key2 and regen2.key1 == regen.key1

    with pytest.raises(HttpResponseError):
        _regen(cs, "k1", "Key3")
    with pytest.raises(ResourceNotFoundError):
        cs.accounts.list_keys("rg-cs", "missing")
    with pytest.raises(ResourceNotFoundError):
        _regen(cs, "missing", "Key1")


def test_deleted_accounts(cs):
    cs.accounts.begin_create("rg-cs", "soft1", _account()).result()
    cs.accounts.begin_create("rg-cs", "soft2", _account()).result()
    cs.accounts.begin_delete("rg-cs", "soft1").result()
    cs.accounts.begin_delete("rg-cs", "soft2").result()

    d = cs.deleted_accounts.get("eastus", "rg-cs", "soft1")
    assert d.name == "soft1" and d.properties.deletion_date
    assert {"soft1", "soft2"} <= {x.name for x in cs.deleted_accounts.list()}

    cs.deleted_accounts.begin_purge("eastus", "rg-cs", "soft1").result()
    with pytest.raises(ResourceNotFoundError):
        cs.deleted_accounts.get("eastus", "rg-cs", "soft1")
    names = {x.name for x in cs.deleted_accounts.list()}
    assert "soft2" in names and "soft1" not in names
    with pytest.raises(ResourceNotFoundError):
        cs.deleted_accounts.begin_purge("eastus", "rg-cs", "soft1").result()
