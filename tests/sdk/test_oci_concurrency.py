# verifies(L2): oci/objectstorage: UpdateBucket, GetBucket
# verifies(L2): oci/identity: CreateUser, UpdateUser, GetUser
"""Clients change the parts of one resource at the same time; none of the changes may be lost."""
import uuid
from concurrent.futures import ThreadPoolExecutor

import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

from conftest import start

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
TENANCY = "ocid1.tenancy.oc1..t"
N = 16
ROUNDS = 40
# Many tags make each rewrite of a record slow enough for requests to overlap.
PADDING = {f"k{i}": "v" * 100 for i in range(60)}


@pytest.fixture(scope="module")
def mcle():
    # An emulator of its own: what these tests leave behind would show in others' listings.
    yield from start()


@pytest.fixture
def make(mcle, tmp_path):
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(rsa.generate_private_key(public_exponent=65537, key_size=2048).private_bytes(
        serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL, serialization.NoEncryption()))
    cfg = {"region": "us-ashburn-1", "tenancy": TENANCY, "user": "ocid1.user.oc1..u",
           "fingerprint": FINGERPRINT, "key_file": str(key_file)}
    signer = oci.signer.Signer(TENANCY, cfg["user"], FINGERPRINT, str(key_file))
    return lambda cls: cls(cfg, signer=signer, service_endpoint=mcle)


def at_once(change, items):
    with ThreadPoolExecutor(N) as pool:
        return list(pool.map(change, items))


def compartment():
    return "ocid1.compartment.oc1.." + uuid.uuid4().hex[:8]


def name():
    return "c" + uuid.uuid4().hex[:10]


def test_bucket_properties_updated_at_once(make):
    store = make(oci.object_storage.ObjectStorageClient)
    m = oci.object_storage.models
    ns = store.get_namespace().data
    for _ in range(ROUNDS):
        bucket = name()
        store.create_bucket(ns, m.CreateBucketDetails(name=bucket, compartment_id=compartment(),
                                                      freeform_tags=PADDING))
        changes = [dict(metadata={"a": "b"}), dict(versioning="Enabled"), dict(object_events_enabled=True),
                   dict(freeform_tags={"c": "d"})]
        at_once(lambda c: store.update_bucket(ns, bucket, m.UpdateBucketDetails(**c)), changes)
        got = store.get_bucket(ns, bucket).data
        assert (got.metadata, got.versioning, got.object_events_enabled,
                got.freeform_tags) == ({"a": "b"}, "Enabled", True, {"c": "d"})


def test_user_fields_updated_at_once(make):
    identity = make(oci.identity.IdentityClient)
    m = oci.identity.models
    for _ in range(ROUNDS):
        user = identity.create_user(m.CreateUserDetails(compartment_id=TENANCY, name=name(), description="d",
                                                        freeform_tags=PADDING)).data.id
        changes = [dict(description="changed"), dict(email="a@example.com"),
                   dict(defined_tags={"ns": {"k": "v"}})]
        at_once(lambda c: identity.update_user(user, m.UpdateUserDetails(**c)), changes)
        got = identity.get_user(user).data
        assert (got.description, got.email, got.defined_tags) == ("changed", "a@example.com", {"ns": {"k": "v"}})
