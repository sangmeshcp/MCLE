# verifies(L2): azure/keyvaultdata: CreateKey, GetKey, GetCurrentKey, UpdateKey, GetKeys, GetKeyVersions, RotateKey, ImportKey
# verifies(L2): azure/keyvaultdata: UpdateCurrentKey
# verifies(L2): azure/keyvaultdata: encrypt, decrypt, sign, verify, wrapKey, unwrapKey, GetRandomBytes
# verifies(L2): azure/keyvaultdata: DeleteKey, GetDeletedKey, GetDeletedKeys, RecoverDeletedKey, PurgeDeletedKey
import hashlib
import time

import pytest
from azure.core.credentials import AccessToken
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.keyvault.keys import JsonWebKey, KeyClient
from azure.keyvault.keys.crypto import (CryptographyClient, EncryptionAlgorithm, KeyWrapAlgorithm,
                                        SignatureAlgorithm)
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import ec, padding, rsa
from cryptography.hazmat.primitives.asymmetric.utils import encode_dss_signature


class _Token:
    def get_token(self, *args, **kwargs):
        return AccessToken("e30.eyJvaWQiOiJ0ZXN0In0.", int(time.time()) + 3600)

    def get_token_info(self, *args, **kwargs):
        return self.get_token()


@pytest.fixture
def kc(mcle_https):
    url, bundle = mcle_https
    return KeyClient(url, _Token(), connection_verify=bundle, verify_challenge_resource=False)


def crypto(kc, mcle_https, kid):
    _, bundle = mcle_https
    return CryptographyClient(kid, _Token(), connection_verify=bundle, verify_challenge_resource=False)


def public_rsa(key):
    return rsa.RSAPublicNumbers(int.from_bytes(key.key.e, "big"), int.from_bytes(key.key.n, "big")).public_key()


def test_rsa_keys_encrypt_wrap_sign(kc, mcle_https):
    key = kc.create_rsa_key("rsa", size=2048, tags={"a": "1"})
    assert key.key_type == "RSA" and len(key.key.n) == 256
    cc = crypto(kc, mcle_https, key.id)

    for alg in (EncryptionAlgorithm.rsa_oaep, EncryptionAlgorithm.rsa_oaep_256, EncryptionAlgorithm.rsa1_5):
        ct = cc.encrypt(alg, b"secret").ciphertext
        assert cc.decrypt(alg, ct).plaintext == b"secret"
    local = public_rsa(key).encrypt(b"local", padding.OAEP(padding.MGF1(hashes.SHA256()), hashes.SHA256(), None))
    assert cc.decrypt(EncryptionAlgorithm.rsa_oaep_256, local).plaintext == b"local"

    wrapped = cc.wrap_key(KeyWrapAlgorithm.rsa_oaep, b"k" * 32).encrypted_key
    assert cc.unwrap_key(KeyWrapAlgorithm.rsa_oaep, wrapped).key == b"k" * 32

    digest = hashlib.sha256(b"doc").digest()
    sig = cc.sign(SignatureAlgorithm.ps256, digest).signature
    public_rsa(key).verify(sig, b"doc", padding.PSS(padding.MGF1(hashes.SHA256()), padding.PSS.AUTO), hashes.SHA256())
    assert cc.verify(SignatureAlgorithm.ps256, digest, sig).is_valid
    sig = cc.sign(SignatureAlgorithm.rs256, digest).signature
    public_rsa(key).verify(sig, b"doc", padding.PKCS1v15(), hashes.SHA256())
    assert not cc.verify(SignatureAlgorithm.rs256, hashlib.sha256(b"x").digest(), sig).is_valid

    rotated = kc.rotate_key("rsa")
    assert rotated.properties.version != key.properties.version
    assert kc.get_key("rsa").properties.version == rotated.properties.version
    assert len(list(kc.list_properties_of_key_versions("rsa"))) == 2
    # The old version still decrypts what it encrypted.
    assert cc.decrypt(EncryptionAlgorithm.rsa_oaep_256, local).plaintext == b"local"

    kc.update_key_properties("rsa", key.properties.version, enabled=False)
    with pytest.raises(HttpResponseError) as e:
        cc.decrypt(EncryptionAlgorithm.rsa_oaep_256, local)
    assert e.value.status_code == 403

    limited = kc.create_rsa_key("signonly", key_operations=["sign", "verify"])
    with pytest.raises(HttpResponseError) as e:
        crypto(kc, mcle_https, limited.id).decrypt(EncryptionAlgorithm.rsa_oaep, b"\0" * 256)
    assert e.value.status_code == 403


def test_ec_keys_and_random(kc, mcle_https):
    key = kc.create_ec_key("ec", curve="P-256")
    assert key.key.crv == "P-256" and key.key_operations == ["sign", "verify"]
    cc = crypto(kc, mcle_https, key.id)
    digest = hashlib.sha256(b"payload").digest()
    sig = cc.sign(SignatureAlgorithm.es256, digest).signature
    assert len(sig) == 64
    pub = ec.EllipticCurvePublicNumbers(int.from_bytes(key.key.x, "big"), int.from_bytes(key.key.y, "big"),
                                        ec.SECP256R1()).public_key()
    der = encode_dss_signature(int.from_bytes(sig[:32], "big"), int.from_bytes(sig[32:], "big"))
    pub.verify(der, b"payload", ec.ECDSA(hashes.SHA256()))
    assert cc.verify(SignatureAlgorithm.es256, digest, sig).is_valid

    p384 = kc.create_ec_key("ec384", curve="P-384")
    assert len(p384.key.x) == 48
    assert len(kc.get_random_bytes(32)) == 32


def test_update_without_a_version_changes_the_latest(kc):
    first = kc.create_ec_key("cur")
    second = kc.create_ec_key("cur")
    updated = kc.update_key_properties("cur", tags={"b": "2"})
    assert updated.properties.version == second.properties.version
    assert updated.properties.tags == {"b": "2"}
    assert not kc.get_key("cur", first.properties.version).properties.tags
    with pytest.raises(ResourceNotFoundError):
        kc.update_key_properties("never-made", tags={"b": "2"})


def test_import_and_soft_delete(kc, mcle_https):
    private = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    nums = private.private_numbers()
    b = lambda i, n=None: i.to_bytes(n or (i.bit_length() + 7) // 8, "big")
    jwk = JsonWebKey(kty="RSA", n=b(nums.public_numbers.n), e=b(nums.public_numbers.e), d=b(nums.d),
                     p=b(nums.p), q=b(nums.q), dp=b(nums.dmp1), dq=b(nums.dmq1), qi=b(nums.iqmp),
                     key_ops=["decrypt", "encrypt", "sign", "verify"])
    imported = kc.import_key("byok", jwk)
    assert imported.key.n == b(nums.public_numbers.n)
    cc = crypto(kc, mcle_https, imported.id)
    ct = private.public_key().encrypt(b"mine", padding.OAEP(padding.MGF1(hashes.SHA1()), hashes.SHA1(), None))
    assert cc.decrypt(EncryptionAlgorithm.rsa_oaep, ct).plaintext == b"mine"

    ec_private = ec.generate_private_key(ec.SECP256R1())
    ecn = ec_private.private_numbers()
    ec_jwk = JsonWebKey(kty="EC", crv="P-256", x=b(ecn.public_numbers.x, 32), y=b(ecn.public_numbers.y, 32),
                        d=b(ecn.private_value, 32), key_ops=["sign", "verify"])
    assert kc.import_key("ecbyok", ec_jwk).key.x == b(ecn.public_numbers.x, 32)

    kc.begin_delete_key("byok").wait()
    assert "byok" in [k.name for k in kc.list_deleted_keys()]
    assert kc.get_deleted_key("byok").name == "byok"
    with pytest.raises(ResourceNotFoundError):
        cc.decrypt(EncryptionAlgorithm.rsa_oaep, ct)
    kc.begin_recover_deleted_key("byok").wait()
    assert cc.decrypt(EncryptionAlgorithm.rsa_oaep, ct).plaintext == b"mine"
    kc.begin_delete_key("byok").wait()
    kc.purge_deleted_key("byok")
    assert "byok" not in [k.name for k in kc.list_properties_of_keys()]
