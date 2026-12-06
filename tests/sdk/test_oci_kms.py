# verifies(L2): oci/kms: CreateVault, ListVaults, GetVault, UpdateVault, ScheduleVaultDeletion, CancelVaultDeletion
# verifies(L2): oci/kms: CreateKey, ListKeys, GetKey, UpdateKey, EnableKey, DisableKey, ScheduleKeyDeletion, CancelKeyDeletion
# verifies(L2): oci/kms: CreateKeyVersion, ListKeyVersions, GetKeyVersion, ScheduleKeyVersionDeletion, CancelKeyVersionDeletion
# verifies(L2): oci/kms: GetWrappingKey, ImportKey, ImportKeyVersion
# verifies(L2): oci/kms: Encrypt, Decrypt, GenerateDataEncryptionKey, Sign, Verify
import base64
import hashlib
import os
from urllib.parse import urlparse

import oci
import pytest
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, padding, rsa

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
COMP = "ocid1.compartment.oc1..c"
M = oci.key_management.models


@pytest.fixture
def clients(mcle, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    cfg = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
           "fingerprint": FINGERPRINT, "key_file": str(key_file)}
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], FINGERPRINT, str(key_file))
    kw = {"signer": signer, "service_endpoint": mcle}
    kv = oci.key_management.KmsVaultClient(cfg, **kw)
    vault = kv.create_vault(M.CreateVaultDetails(compartment_id=COMP, display_name="v", vault_type="DEFAULT")).data
    km = oci.key_management.KmsManagementClient(cfg, **kw)
    km.base_client.session.headers["Host"] = urlparse(vault.management_endpoint).netloc
    kc = oci.key_management.KmsCryptoClient(cfg, **kw)
    kc.base_client.session.headers["Host"] = urlparse(vault.crypto_endpoint).netloc
    return kv, vault, km, kc


def b64(b):
    return base64.b64encode(b).decode()


def test_vaults(clients):
    kv, vault, _, _ = clients
    assert vault.id in [v.id for v in kv.list_vaults(COMP).data]
    assert kv.update_vault(vault.id, M.UpdateVaultDetails(display_name="renamed")).data.display_name == "renamed"
    assert kv.get_vault(vault.id).data.display_name == "renamed"
    assert kv.schedule_vault_deletion(vault.id, M.ScheduleVaultDeletionDetails()).data.lifecycle_state == "PENDING_DELETION"
    assert kv.cancel_vault_deletion(vault.id).data.lifecycle_state == "ACTIVE"


def test_aes_keys_and_versions(clients):
    _, vault, km, kc = clients
    key = km.create_key(M.CreateKeyDetails(compartment_id=COMP, display_name="aes",
                                           key_shape=M.KeyShape(algorithm="AES", length=32))).data
    assert key.id in [k.id for k in km.list_keys(COMP).data]
    ct = kc.encrypt(M.EncryptDataDetails(key_id=key.id, plaintext=b64(b"hello"),
                                         associated_data={"app": "a"})).data
    assert ct.key_version_id == key.current_key_version
    out = kc.decrypt(M.DecryptDataDetails(key_id=key.id, ciphertext=ct.ciphertext, associated_data={"app": "a"})).data
    assert base64.b64decode(out.plaintext) == b"hello" and out.key_version_id == key.current_key_version
    with pytest.raises(oci.exceptions.ServiceError) as e:
        kc.decrypt(M.DecryptDataDetails(key_id=key.id, ciphertext=ct.ciphertext))
    assert e.value.status == 400

    dek = kc.generate_data_encryption_key(M.GenerateKeyDetails(
        key_id=key.id, include_plaintext_key=True, key_shape=M.KeyShape(algorithm="AES", length=16))).data
    assert len(base64.b64decode(dek.plaintext)) == 16
    got = kc.decrypt(M.DecryptDataDetails(key_id=key.id, ciphertext=dek.ciphertext)).data.plaintext
    assert got == dek.plaintext

    old = key.current_key_version
    v2 = km.create_key_version(key.id).data
    assert km.get_key(key.id).data.current_key_version == v2.id
    assert {v.id for v in km.list_key_versions(key.id).data} == {old, v2.id}
    assert kc.encrypt(M.EncryptDataDetails(key_id=key.id, plaintext=b64(b"x"))).data.key_version_id == v2.id
    assert km.get_key_version(key.id, old).data.key_id == key.id
    v = km.schedule_key_version_deletion(key.id, old, M.ScheduleKeyVersionDeletionDetails()).data
    assert v.lifecycle_state == "PENDING_DELETION"
    with pytest.raises(oci.exceptions.ServiceError) as e:
        kc.decrypt(M.DecryptDataDetails(key_id=key.id, ciphertext=ct.ciphertext, associated_data={"app": "a"}))
    assert e.value.status == 409
    assert km.cancel_key_version_deletion(key.id, old).data.lifecycle_state == "ENABLED"
    kc.decrypt(M.DecryptDataDetails(key_id=key.id, ciphertext=ct.ciphertext, associated_data={"app": "a"}))

    km.update_key(key.id, M.UpdateKeyDetails(display_name="renamed"))
    km.disable_key(key.id)
    with pytest.raises(oci.exceptions.ServiceError) as e:
        kc.encrypt(M.EncryptDataDetails(key_id=key.id, plaintext=b64(b"x")))
    assert e.value.status == 409
    assert km.enable_key(key.id).data.lifecycle_state == "ENABLED"
    assert km.schedule_key_deletion(key.id, M.ScheduleKeyDeletionDetails()).data.lifecycle_state == "PENDING_DELETION"
    assert km.cancel_key_deletion(key.id).data.lifecycle_state == "ENABLED"


def test_asymmetric_keys(clients):
    _, _, km, kc = clients
    rsa_key = km.create_key(M.CreateKeyDetails(compartment_id=COMP, display_name="rsa",
                                               key_shape=M.KeyShape(algorithm="RSA", length=256))).data
    pem = km.get_key_version(rsa_key.id, rsa_key.current_key_version).data.public_key
    pub = serialization.load_pem_public_key(pem.encode())
    sig = kc.sign(M.SignDataDetails(key_id=rsa_key.id, message=b64(b"doc"),
                                    signing_algorithm="SHA_256_RSA_PKCS_PSS")).data.signature
    pub.verify(base64.b64decode(sig), b"doc", padding.PSS(padding.MGF1(hashes.SHA256()), 32), hashes.SHA256())
    assert kc.verify(M.VerifyDataDetails(key_id=rsa_key.id, key_version_id=rsa_key.current_key_version,
                                         message=b64(b"doc"), signature=sig,
                                         signing_algorithm="SHA_256_RSA_PKCS_PSS")).data.is_signature_valid
    local = pub.encrypt(b"wrapped", padding.OAEP(padding.MGF1(hashes.SHA256()), hashes.SHA256(), None))
    out = kc.decrypt(M.DecryptDataDetails(key_id=rsa_key.id, ciphertext=b64(local),
                                          encryption_algorithm="RSA_OAEP_SHA_256")).data
    assert base64.b64decode(out.plaintext) == b"wrapped"

    ec_key = km.create_key(M.CreateKeyDetails(compartment_id=COMP, display_name="ec",
                                              key_shape=M.KeyShape(algorithm="ECDSA", length=32, curve_id="NIST_P256"))).data
    digest = hashlib.sha256(b"payload").digest()
    sig = kc.sign(M.SignDataDetails(key_id=ec_key.id, message=b64(digest), message_type="DIGEST",
                                    signing_algorithm="ECDSA_SHA_256")).data.signature
    pem = km.get_key_version(ec_key.id, ec_key.current_key_version).data.public_key
    serialization.load_pem_public_key(pem.encode()).verify(base64.b64decode(sig), b"payload", ec.ECDSA(hashes.SHA256()))
    assert not kc.verify(M.VerifyDataDetails(key_id=ec_key.id, key_version_id=ec_key.current_key_version,
                                             message=b64(b"other"), signature=sig,
                                             signing_algorithm="ECDSA_SHA_256")).data.is_signature_valid


def test_imported_keys(clients):
    _, _, km, kc = clients
    wrapping = km.get_wrapping_key().data
    pub = serialization.load_pem_public_key(wrapping.public_key.encode())

    def wrapped(material):
        ct = pub.encrypt(material, padding.OAEP(padding.MGF1(hashes.SHA256()), hashes.SHA256(), None))
        return M.WrappedImportKey(key_material=b64(ct), wrapping_algorithm="RSA_OAEP_SHA256")

    first, second = os.urandom(32), os.urandom(32)
    key = km.import_key(M.ImportKeyDetails(compartment_id=COMP, display_name="byok",
                                           key_shape=M.KeyShape(algorithm="AES", length=32),
                                           wrapped_import_key=wrapped(first))).data
    assert km.get_key_version(key.id, key.current_key_version).data.origin == "EXTERNAL"
    ct = kc.encrypt(M.EncryptDataDetails(key_id=key.id, plaintext=b64(b"byok"))).data.ciphertext
    v2 = km.import_key_version(key.id, M.ImportKeyVersionDetails(wrapped_import_key=wrapped(second))).data
    assert km.get_key(key.id).data.current_key_version == v2.id
    assert base64.b64decode(kc.decrypt(M.DecryptDataDetails(key_id=key.id, ciphertext=ct)).data.plaintext) == b"byok"
