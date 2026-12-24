# verifies(L2): gcp/secretmanager: projects.secrets.create, projects.secrets.get, projects.secrets.list, projects.secrets.patch, projects.secrets.delete
# verifies(L2): gcp/secretmanager: projects.locations.secrets.create, projects.locations.secrets.get, projects.locations.secrets.list, projects.locations.secrets.patch, projects.locations.secrets.delete
# verifies(L2): gcp/secretmanager: projects.locations.secrets.addVersion, projects.locations.secrets.versions.access, projects.locations.secrets.versions.get, projects.locations.secrets.versions.list
# verifies(L2): gcp/secretmanager: projects.locations.secrets.versions.enable, projects.locations.secrets.versions.disable, projects.locations.secrets.versions.destroy
"""Global and regional secrets through the Secret Manager client."""
import uuid

import pytest
import requests
from google.api_core import exceptions as ex
from google.cloud import secretmanager

from conftest import start
from test_gcp_secrets_l2 import c  # noqa: F401  (fixture)

AUTO = {"replication": {"automatic": {}}}
State = secretmanager.SecretVersion.State


def parent_and_extra(location):
    if location:
        return f"projects/crud/locations/{location}", {}
    return "projects/crud", AUTO


@pytest.mark.parametrize("location", [None, "europe-west1"])
def test_secrets(c, location):  # noqa: F811
    parent, extra = parent_and_extra(location)
    ids = [f"s{uuid.uuid4().hex[:8]}" for _ in range(3)]
    for i in ids:
        made = c.create_secret(request={"parent": parent, "secret_id": i, "secret": {**extra, "labels": {"a": "1"}}})
        assert made.name == f"{parent}/secrets/{i}" and made.create_time and made.etag
    name = f"{parent}/secrets/{ids[0]}"
    with pytest.raises(ex.Conflict):
        c.create_secret(request={"parent": parent, "secret_id": ids[0], "secret": extra})
    with pytest.raises(ex.BadRequest):
        c.create_secret(request={"parent": parent, "secret_id": "wrong", "secret": {} if extra else AUTO})
    assert c.get_secret(name=name).labels == {"a": "1"}
    listed = [s.name for s in c.list_secrets(request={"parent": parent, "page_size": 2})]
    assert sorted(listed) == sorted(f"{parent}/secrets/{i}" for i in ids)
    with pytest.raises(ex.BadRequest):
        list(c.list_secrets(request={"parent": parent, "filter": "labels.a=1"}))

    patched = c.update_secret(secret={"name": name, "labels": {"b": "2"}}, update_mask={"paths": ["labels"]})
    assert patched.labels == {"b": "2"}
    with pytest.raises(ex.BadRequest):
        c.update_secret(secret={"name": name, "rotation": {"rotation_period": {"seconds": 3600}}},
                        update_mask={"paths": ["rotation"]})

    v1 = c.add_secret_version(parent=name, payload={"data": b"one"})
    v2 = c.add_secret_version(parent=name, payload={"data": b"two"})
    assert c.access_secret_version(name=f"{name}/versions/latest").payload.data == b"two"
    assert c.get_secret_version(name=v1.name).state == State.ENABLED
    assert c.disable_secret_version(name=v2.name).state == State.DISABLED
    with pytest.raises(ex.BadRequest):
        c.access_secret_version(name=v2.name)
    assert c.enable_secret_version(name=v2.name).state == State.ENABLED
    assert c.destroy_secret_version(name=v1.name).state == State.DESTROYED
    assert [v.state for v in c.list_secret_versions(parent=name)] == [State.ENABLED, State.DESTROYED]

    c.delete_secret(name=name)
    with pytest.raises(ex.NotFound):
        c.get_secret(name=name)
    with pytest.raises(ex.NotFound):
        c.access_secret_version(name=v2.name)


@pytest.fixture
def clocked():
    yield from start({"MCLE_CLOCK": "fixed:2030-01-01T00:00:00Z"})


def test_a_secret_expires(clocked):
    from google.api_core.client_options import ClientOptions
    from google.auth.credentials import AnonymousCredentials

    client = secretmanager.SecretManagerServiceClient(
        transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=clocked))
    name = client.create_secret(request={
        "parent": "projects/ttl", "secret_id": "short", "secret": {**AUTO, "ttl": {"seconds": 60}}}).name
    assert client.get_secret(name=name).expire_time.minute == 1
    client.add_secret_version(parent=name, payload={"data": b"x"})
    requests.post(f"{clocked}/_mcle/clock/advance", json={"ms": 61_000}).raise_for_status()
    with pytest.raises(ex.NotFound):
        client.access_secret_version(name=f"{name}/versions/1")
    with pytest.raises(ex.NotFound):
        client.get_secret(name=name)
    assert list(client.list_secrets(parent="projects/ttl")) == []
