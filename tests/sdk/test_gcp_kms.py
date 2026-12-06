# verifies(L2): gcp/cloudkms: projects.locations.keyRings.create, projects.locations.keyRings.get, projects.locations.keyRings.list
# verifies(L2): gcp/cloudkms: projects.locations.keyRings.cryptoKeys.create, projects.locations.keyRings.cryptoKeys.get, projects.locations.keyRings.cryptoKeys.list, projects.locations.keyRings.cryptoKeys.patch
# verifies(L2): gcp/cloudkms: projects.locations.keyRings.cryptoKeys.encrypt, projects.locations.keyRings.cryptoKeys.decrypt, projects.locations.keyRings.cryptoKeys.updatePrimaryVersion
# verifies(L2): gcp/cloudkms: projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.create, projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.get, projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.list, projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.patch
# verifies(L2): gcp/cloudkms: projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.destroy, projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.restore
# verifies(L2): gcp/cloudkms: projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.asymmetricSign, projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.asymmetricDecrypt, projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.getPublicKey
# verifies(L2): gcp/cloudkms: projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.macSign, projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.macVerify, projects.locations.generateRandomBytes
# verifies(L2): gcp/cloudkms: projects.locations.keyRings.importJobs.create, projects.locations.keyRings.importJobs.get, projects.locations.keyRings.importJobs.list, projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.import
import hashlib
import os

import pytest
import requests
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, padding
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import kms
from google.protobuf import duration_pb2, field_mask_pb2

from conftest import start

V = kms.CryptoKeyVersion.CryptoKeyVersionState
LOC = "projects/p1/locations/global"


def client(url):
    return kms.KeyManagementServiceClient(
        transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=url)
    )


def crc32c(data):
    crc = 0xFFFFFFFF
    for b in data:
        crc ^= b
        for _ in range(8):
            crc = (crc >> 1) ^ 0x82F63B78 if crc & 1 else crc >> 1
    return crc ^ 0xFFFFFFFF


def ring(c, name):
    c.create_key_ring(request={"parent": LOC, "key_ring_id": name, "key_ring": {}})
    return f"{LOC}/keyRings/{name}"


def key(c, parent, name, purpose, algorithm=None, **extra):
    k = {"purpose": purpose, **extra}
    if algorithm:
        k["version_template"] = {"algorithm": algorithm}
    return c.create_crypto_key(request={"parent": parent, "crypto_key_id": name, "crypto_key": k})


def test_symmetric_keys_and_versions(mcle):
    c = client(mcle)
    r = ring(c, "sym")
    assert c.get_key_ring(request={"name": r}).name == r
    k = key(c, r, "k", kms.CryptoKey.CryptoKeyPurpose.ENCRYPT_DECRYPT)
    assert k.primary.name == f"{r}/cryptoKeys/k/cryptoKeyVersions/1" and k.primary.state == V.ENABLED
    assert [x.name for x in c.list_crypto_keys(request={"parent": r})] == [k.name]

    out = c.encrypt(request={"name": k.name, "plaintext": b"hello", "additional_authenticated_data": b"aad",
                             "plaintext_crc32c": crc32c(b"hello")})
    assert out.verified_plaintext_crc32c and out.ciphertext_crc32c == crc32c(out.ciphertext)
    assert out.name == k.primary.name
    d = c.decrypt(request={"name": k.name, "ciphertext": out.ciphertext, "additional_authenticated_data": b"aad"})
    assert d.plaintext == b"hello" and d.plaintext_crc32c == crc32c(b"hello") and d.used_primary
    with pytest.raises(ex.BadRequest):
        c.decrypt(request={"name": k.name, "ciphertext": out.ciphertext})
    with pytest.raises(ex.BadRequest):
        c.encrypt(request={"name": k.name, "plaintext": b"x", "plaintext_crc32c": 1})

    v2 = c.create_crypto_key_version(request={"parent": k.name, "crypto_key_version": {}})
    assert v2.name.endswith("/2") and v2.state == V.ENABLED
    k = c.update_crypto_key_primary_version(request={"name": k.name, "crypto_key_version_id": "2"})
    assert k.primary.name == v2.name
    assert c.encrypt(request={"name": k.name, "plaintext": b"x"}).name == v2.name
    assert not c.decrypt(request={"name": k.name, "ciphertext": out.ciphertext,
                                  "additional_authenticated_data": b"aad"}).used_primary

    v1 = f"{k.name}/cryptoKeyVersions/1"
    c.update_crypto_key_version(request={"crypto_key_version": {"name": v1, "state": V.DISABLED},
                                         "update_mask": field_mask_pb2.FieldMask(paths=["state"])})
    with pytest.raises(ex.BadRequest) as e:
        c.decrypt(request={"name": k.name, "ciphertext": out.ciphertext, "additional_authenticated_data": b"aad"})
    assert "DISABLED" in str(e.value)
    assert c.get_crypto_key_version(request={"name": v1}).state == V.DISABLED
    c.update_crypto_key(request={"crypto_key": {"name": k.name, "labels": {"env": "dev"}},
                                 "update_mask": field_mask_pb2.FieldMask(paths=["labels"])})
    assert c.get_crypto_key(request={"name": k.name}).labels["env"] == "dev"
    assert len(c.generate_random_bytes(request={"location": LOC, "length_bytes": 32,
                                                "protection_level": kms.ProtectionLevel.HSM}).data) == 32


def test_asymmetric_and_mac_keys(mcle):
    c = client(mcle)
    r = ring(c, "asym")
    P = kms.CryptoKey.CryptoKeyPurpose
    A = kms.CryptoKeyVersion.CryptoKeyVersionAlgorithm

    signer = key(c, r, "rsa-sign", P.ASYMMETRIC_SIGN, A.RSA_SIGN_PSS_2048_SHA256)
    v = f"{signer.name}/cryptoKeyVersions/1"
    pk = c.get_public_key(request={"name": v})
    assert pk.algorithm == A.RSA_SIGN_PSS_2048_SHA256 and pk.pem_crc32c == crc32c(pk.pem.encode())
    pub = serialization.load_pem_public_key(pk.pem.encode())
    digest = hashlib.sha256(b"doc").digest()
    sig = c.asymmetric_sign(request={"name": v, "digest": {"sha256": digest},
                                     "digest_crc32c": crc32c(digest)})
    assert sig.verified_digest_crc32c and sig.name == v
    pub.verify(sig.signature, b"doc", padding.PSS(padding.MGF1(hashes.SHA256()), 32), hashes.SHA256())

    ecdsa = key(c, r, "ec", P.ASYMMETRIC_SIGN, A.EC_SIGN_P256_SHA256)
    v = f"{ecdsa.name}/cryptoKeyVersions/1"
    sig = c.asymmetric_sign(request={"name": v, "data": b"raw"}).signature
    pub = serialization.load_pem_public_key(c.get_public_key(request={"name": v}).pem.encode())
    pub.verify(sig, b"raw", ec.ECDSA(hashes.SHA256()))

    dec = key(c, r, "rsa-dec", P.ASYMMETRIC_DECRYPT, A.RSA_DECRYPT_OAEP_3072_SHA256)
    v = f"{dec.name}/cryptoKeyVersions/1"
    pub = serialization.load_pem_public_key(c.get_public_key(request={"name": v}).pem.encode())
    ct = pub.encrypt(b"secret", padding.OAEP(padding.MGF1(hashes.SHA256()), hashes.SHA256(), None))
    assert c.asymmetric_decrypt(request={"name": v, "ciphertext": ct}).plaintext == b"secret"
    with pytest.raises(ex.BadRequest):
        c.encrypt(request={"name": dec.name, "plaintext": b"x"})

    mac = key(c, r, "mac", P.MAC, A.HMAC_SHA256)
    v = f"{mac.name}/cryptoKeyVersions/1"
    m = c.mac_sign(request={"name": v, "data": b"data"})
    assert m.mac_crc32c == crc32c(m.mac)
    assert c.mac_verify(request={"name": v, "data": b"data", "mac": m.mac}).success
    assert not c.mac_verify(request={"name": v, "data": b"other", "mac": m.mac}).success


def test_import_jobs(mcle):
    c = client(mcle)
    r = ring(c, "byok")
    job = c.create_import_job(request={"parent": r, "import_job_id": "job", "import_job": {
        "import_method": kms.ImportJob.ImportMethod.RSA_OAEP_3072_SHA256,
        "protection_level": kms.ProtectionLevel.SOFTWARE}})
    assert job.state == kms.ImportJob.ImportJobState.ACTIVE
    assert [j.name for j in c.list_import_jobs(request={"parent": r})] == [job.name]
    assert c.get_import_job(request={"name": job.name}).public_key.pem == job.public_key.pem

    k = c.create_crypto_key(request={"parent": r, "crypto_key_id": "k", "skip_initial_version_creation": True,
                                     "crypto_key": {"purpose": kms.CryptoKey.CryptoKeyPurpose.ENCRYPT_DECRYPT}})
    assert not k.primary.name
    material = os.urandom(32)
    pub = serialization.load_pem_public_key(job.public_key.pem.encode())
    wrapped = pub.encrypt(material, padding.OAEP(padding.MGF1(hashes.SHA256()), hashes.SHA256(), None))
    v = c.import_crypto_key_version(request={
        "parent": k.name, "import_job": job.name, "wrapped_key": wrapped,
        "algorithm": kms.CryptoKeyVersion.CryptoKeyVersionAlgorithm.GOOGLE_SYMMETRIC_ENCRYPTION})
    assert v.state == V.ENABLED and v.import_job == job.name
    ct = c.encrypt(request={"name": k.name, "plaintext": b"byok"}).ciphertext
    assert c.decrypt(request={"name": k.name, "ciphertext": ct}).plaintext == b"byok"


@pytest.fixture(scope="module")
def fixed():
    yield from start({"MCLE_CLOCK": "fixed:2026-01-01T10:00:00Z"})


def test_scheduled_destruction(fixed):
    c = client(fixed)
    r = ring(c, "destroy")
    k = c.create_crypto_key(request={"parent": r, "crypto_key_id": "k", "crypto_key": {
        "purpose": kms.CryptoKey.CryptoKeyPurpose.ENCRYPT_DECRYPT,
        "destroy_scheduled_duration": duration_pb2.Duration(seconds=86400)}})
    ct = c.encrypt(request={"name": k.name, "plaintext": b"x"}).ciphertext
    v = c.destroy_crypto_key_version(request={"name": k.primary.name})
    assert v.state == V.DESTROY_SCHEDULED
    assert c.restore_crypto_key_version(request={"name": v.name}).state == V.DISABLED
    c.update_crypto_key_version(request={"crypto_key_version": {"name": v.name, "state": V.ENABLED},
                                         "update_mask": field_mask_pb2.FieldMask(paths=["state"])})
    assert c.decrypt(request={"name": k.name, "ciphertext": ct}).plaintext == b"x"
    c.destroy_crypto_key_version(request={"name": v.name})
    requests.post(f"{fixed}/_mcle/clock/advance", json={"ms": 2 * 86400 * 1000})
    got = c.get_crypto_key_version(request={"name": v.name})
    assert got.state == V.DESTROYED and got.destroy_event_time
    assert c.get_crypto_key(request={"name": k.name}).primary.state == V.DESTROYED
    assert [x.state for x in c.list_crypto_key_versions(request={"parent": k.name})] == [V.DESTROYED]
    with pytest.raises(ex.BadRequest):
        c.decrypt(request={"name": k.name, "ciphertext": ct})
