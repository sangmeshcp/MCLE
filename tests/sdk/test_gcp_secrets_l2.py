# verifies(L2): gcp/secretmanager: projects.secrets.addVersion, projects.secrets.versions.access, projects.secrets.versions.get, projects.secrets.versions.list
# verifies(L2): gcp/secretmanager: projects.secrets.versions.enable, projects.secrets.versions.disable, projects.secrets.versions.destroy
import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import secretmanager
from google.protobuf import duration_pb2, field_mask_pb2

S = secretmanager.SecretVersion.State


def crc32c(data):
    crc = 0xFFFFFFFF
    for b in data:
        crc ^= b
        for _ in range(8):
            crc = (crc >> 1) ^ 0x82F63B78 if crc & 1 else crc >> 1
    return crc ^ 0xFFFFFFFF


@pytest.fixture
def c(mcle):
    return secretmanager.SecretManagerServiceClient(
        transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle)
    )


def status(fn, **kw):
    """The gRPC status of a failed REST call (the client maps errors by HTTP status only)."""
    with pytest.raises(ex.GoogleAPICallError) as e:
        fn(**kw)
    return e.value.code, e.value.response.json()["error"]["status"]


def add(c, secret, data, crc=None):
    payload = {"data": data}
    if crc is not None:
        payload["data_crc32c"] = crc
    return c.add_secret_version(request={"parent": secret, "payload": payload})


def test_versions_states_and_checksums(c):
    s = c.create_secret(request={"parent": "projects/l2", "secret_id": "v", "secret": {"replication": {"automatic": {}}}}).name
    v1 = add(c, s, b"one", crc32c(b"one"))
    assert v1.name == f"{s}/versions/1" and v1.state == S.ENABLED and v1.client_specified_payload_checksum
    assert status(add, c=c, secret=s, data=b"two", crc=12345) == (400, "INVALID_ARGUMENT")
    v2 = add(c, s, b"two")
    assert not v2.client_specified_payload_checksum

    got = c.access_secret_version(name=f"{s}/versions/latest")
    assert got.name == v2.name and got.payload.data == b"two"
    assert got.payload.data_crc32c == crc32c(b"two")

    c.disable_secret_version(name=v2.name)
    assert status(c.access_secret_version, name=f"{s}/versions/latest") == (400, "FAILED_PRECONDITION")
    assert c.access_secret_version(name=v1.name).payload.data == b"one"
    assert [v.name for v in c.list_secret_versions(request={"parent": s, "filter": "state:ENABLED"})] == [v1.name]
    assert [v.name for v in c.list_secret_versions(parent=s)] == [v2.name, v1.name]

    destroyed = c.destroy_secret_version(name=v1.name)
    assert destroyed.state == S.DESTROYED and destroyed.destroy_time
    assert status(c.access_secret_version, name=v1.name) == (400, "FAILED_PRECONDITION")
    assert status(c.enable_secret_version, name=v1.name) == (400, "FAILED_PRECONDITION")
    assert c.enable_secret_version(name=v2.name).state == S.ENABLED
    with pytest.raises(ex.NotFound):
        c.get_secret_version(name=f"{s}/versions/9")


def test_aliases_and_delayed_destruction(c):
    s = c.create_secret(request={"parent": "projects/l2", "secret_id": "a", "secret": {
        "replication": {"automatic": {}}, "version_destroy_ttl": duration_pb2.Duration(seconds=86400)}}).name
    add(c, s, b"one")
    add(c, s, b"two")
    c.update_secret(request={"secret": {"name": s, "version_aliases": {"stable": 1}},
                             "update_mask": field_mask_pb2.FieldMask(paths=["version_aliases"])})
    assert c.access_secret_version(name=f"{s}/versions/stable").payload.data == b"one"

    pending = c.destroy_secret_version(name=f"{s}/versions/2")
    assert pending.state == S.DISABLED and pending.scheduled_destroy_time
    assert c.enable_secret_version(name=f"{s}/versions/2").state == S.ENABLED
    assert not c.get_secret_version(name=f"{s}/versions/2").scheduled_destroy_time

    c.delete_secret(name=s)
    c.create_secret(request={"parent": "projects/l2", "secret_id": "a", "secret": {"replication": {"automatic": {}}}})
    assert list(c.list_secret_versions(parent=s)) == []
