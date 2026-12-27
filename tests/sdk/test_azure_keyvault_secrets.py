# verifies(L2): azure/keyvaultdata: SetSecret, GetSecret, UpdateSecret, GetSecrets, GetSecretVersions
# verifies(L2): azure/keyvaultdata: UpdateCurrentSecret
# verifies(L2): azure/keyvaultdata: DeleteSecret, GetDeletedSecret, GetDeletedSecrets, RecoverDeletedSecret, PurgeDeletedSecret
import time

import pytest
from azure.core.credentials import AccessToken
from azure.core.exceptions import HttpResponseError, ResourceExistsError, ResourceNotFoundError
from azure.keyvault.secrets import SecretClient


class _Token:
    def get_token(self, *args, **kwargs):
        return AccessToken("e30.eyJvaWQiOiJ0ZXN0In0.", int(time.time()) + 3600)

    def get_token_info(self, *args, **kwargs):
        return self.get_token()


@pytest.fixture
def kv(mcle_https):
    url, bundle = mcle_https
    # The vault is named by the host's first label; localhost is not *.vault.azure.net.
    return SecretClient(url, _Token(), connection_verify=bundle, verify_challenge_resource=False)


def test_versions_and_enabled_state(kv):
    first = kv.set_secret("app", "one", content_type="text/plain", tags={"a": "1"})
    second = kv.set_secret("app", "two")
    assert first.properties.version != second.properties.version
    assert kv.get_secret("app").value == "two"
    assert kv.get_secret("app", first.properties.version).value == "one"
    assert {p.version for p in kv.list_properties_of_secret_versions("app")} == {first.properties.version, second.properties.version}
    assert "app" in [p.name for p in kv.list_properties_of_secrets()]

    p = kv.update_secret_properties("app", first.properties.version, enabled=False, tags={"b": "2"})
    assert p.enabled is False and p.tags == {"b": "2"} and p.content_type == "text/plain"
    with pytest.raises(HttpResponseError) as e:
        kv.get_secret("app", first.properties.version)
    assert e.value.status_code == 403
    assert kv.get_secret("app").value == "two"
    kv.update_secret_properties("app", first.properties.version, enabled=True)
    assert kv.get_secret("app", first.properties.version).value == "one"


def test_update_without_a_version_changes_the_latest(kv):
    first = kv.set_secret("cur", "one", tags={"a": "1"})
    second = kv.set_secret("cur", "two")
    updated = kv.update_secret_properties("cur", tags={"b": "2"})
    assert updated.version == second.properties.version and updated.tags == {"b": "2"}
    assert kv.get_secret("cur", first.properties.version).properties.tags == {"a": "1"}
    with pytest.raises(ResourceNotFoundError):
        kv.update_secret_properties("never-made", tags={"b": "2"})


def test_soft_delete_recover_and_purge(kv):
    kv.set_secret("gone", "x")
    deleted = kv.begin_delete_secret("gone").result()
    assert deleted.recovery_id.endswith("/deletedsecrets/gone")
    assert (deleted.scheduled_purge_date - deleted.deleted_date).days == 90
    with pytest.raises(ResourceNotFoundError):
        kv.get_secret("gone")
    with pytest.raises(ResourceExistsError):
        kv.set_secret("gone", "y")
    assert "gone" in [d.name for d in kv.list_deleted_secrets()]
    assert "gone" not in [p.name for p in kv.list_properties_of_secrets()]

    kv.begin_recover_deleted_secret("gone").result()
    assert kv.get_secret("gone").value == "x"

    kv.begin_delete_secret("gone").result()
    kv.purge_deleted_secret("gone")
    with pytest.raises(ResourceNotFoundError):
        kv.get_deleted_secret("gone")
    assert kv.set_secret("gone", "new").value == "new"
