# verifies(L2): azure/keyvaultdata: GetKeyRotationPolicy, UpdateKeyRotationPolicy, GetCurrentSecret
import time

import pytest
from azure.core.credentials import AccessToken
from azure.core.exceptions import ResourceNotFoundError
from azure.keyvault.keys import KeyClient, KeyRotationLifetimeAction, KeyRotationPolicyAction
from azure.keyvault.secrets import SecretClient


class _Token:
    def get_token(self, *args, **kwargs):
        return AccessToken("e30.eyJvaWQiOiJ0ZXN0In0.", int(time.time()) + 3600)

    def get_token_info(self, *args, **kwargs):
        return self.get_token()


@pytest.fixture
def kc(mcle_https):
    url, bundle = mcle_https
    return KeyClient(url, _Token(), connection_verify=bundle, verify_challenge_resource=False)


@pytest.fixture
def sc(mcle_https):
    url, bundle = mcle_https
    return SecretClient(url, _Token(), connection_verify=bundle, verify_challenge_resource=False)


def test_key_rotation_policy(kc):
    kc.create_rsa_key("rot-key")
    default = kc.get_key_rotation_policy("rot-key")
    assert default.id.endswith("/keys/rot-key/rotationpolicy")
    assert default.lifetime_actions and default.created_on

    actions = [KeyRotationLifetimeAction(KeyRotationPolicyAction.rotate, time_after_create="P90D"),
               KeyRotationLifetimeAction(KeyRotationPolicyAction.notify, time_before_expiry="P29D")]
    updated = kc.update_key_rotation_policy("rot-key", default, lifetime_actions=actions, expires_in="P120D")
    assert updated.expires_in == "P120D"
    assert {a.action for a in updated.lifetime_actions} == {"Rotate", "Notify"}
    again = kc.get_key_rotation_policy("rot-key")
    assert again.expires_in == "P120D" and len(again.lifetime_actions) == 2
    assert again.updated_on >= again.created_on

    with pytest.raises(ResourceNotFoundError):
        kc.get_key_rotation_policy("no-such-key")
    with pytest.raises(ResourceNotFoundError):
        kc.update_key_rotation_policy("no-such-key", default, expires_in="P30D")


def test_get_current_secret_returns_latest_version(sc):
    first = sc.set_secret("cur", "one")
    second = sc.set_secret("cur", "two")
    got = sc.get_secret("cur")
    assert got.value == "two" and got.properties.version == second.properties.version
    assert got.properties.version != first.properties.version
    with pytest.raises(ResourceNotFoundError):
        sc.get_secret("no-such-secret")
