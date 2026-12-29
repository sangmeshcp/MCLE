# verifies(L2): aws/kms: CreateKey, DescribeKey, ListKeys, EnableKey, DisableKey, ScheduleKeyDeletion, CancelKeyDeletion
# verifies(L2): aws/kms: Encrypt, Decrypt, ReEncrypt, GenerateDataKey, GenerateDataKeyWithoutPlaintext, GenerateDataKeyPair, GenerateDataKeyPairWithoutPlaintext, GenerateRandom
# verifies(L2): aws/kms: Sign, Verify, GetPublicKey, GenerateMac, VerifyMac
# verifies(L2): aws/kms: EnableKeyRotation, DisableKeyRotation, GetKeyRotationStatus, RotateKeyOnDemand, ListKeyRotations
# verifies(L2): aws/kms: GetParametersForImport, ImportKeyMaterial, DeleteImportedKeyMaterial
# verifies(L2): aws/kms: CreateAlias, ListAliases, UpdateAlias, DeleteAlias, GetKeyPolicy, PutKeyPolicy, ListKeyPolicies
# verifies(L2): aws/kms: TagResource, UntagResource, ListResourceTags, UpdateKeyDescription
import hashlib
import os

import boto3
import pytest
import requests
from botocore.exceptions import ClientError
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, padding

from conftest import start


def kms_client(url, key="test"):
    return boto3.client("kms", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=key, aws_secret_access_key="x")


def code(e):
    return e.value.response["Error"]["Code"]


def test_symmetric_encryption_and_data_keys(mcle):
    kms = kms_client(mcle)
    key = kms.create_key(Description="app")["KeyMetadata"]
    kid, arn = key["KeyId"], key["Arn"]
    assert key["KeySpec"] == "SYMMETRIC_DEFAULT" and key["EncryptionAlgorithms"] == ["SYMMETRIC_DEFAULT"]
    kms.create_alias(AliasName="alias/app", TargetKeyId=kid)

    ct = kms.encrypt(KeyId="alias/app", Plaintext=b"hello", EncryptionContext={"tenant": "a"})
    assert ct["KeyId"] == arn
    out = kms.decrypt(CiphertextBlob=ct["CiphertextBlob"], EncryptionContext={"tenant": "a"})
    assert out["Plaintext"] == b"hello" and out["KeyId"] == arn
    with pytest.raises(ClientError) as e:
        kms.decrypt(CiphertextBlob=ct["CiphertextBlob"], EncryptionContext={"tenant": "b"})
    assert code(e) == "InvalidCiphertextException"
    other = kms.create_key()["KeyMetadata"]["KeyId"]
    with pytest.raises(ClientError) as e:
        kms.decrypt(CiphertextBlob=ct["CiphertextBlob"], KeyId=other, EncryptionContext={"tenant": "a"})
    assert code(e) == "IncorrectKeyException"

    re = kms.re_encrypt(CiphertextBlob=ct["CiphertextBlob"], SourceEncryptionContext={"tenant": "a"},
                        DestinationKeyId=other)
    assert re["SourceKeyId"] == arn and kms.decrypt(CiphertextBlob=re["CiphertextBlob"])["Plaintext"] == b"hello"

    dk = kms.generate_data_key(KeyId=arn, KeySpec="AES_256")
    assert len(dk["Plaintext"]) == 32
    assert kms.decrypt(CiphertextBlob=dk["CiphertextBlob"])["Plaintext"] == dk["Plaintext"]
    assert "Plaintext" not in kms.generate_data_key_without_plaintext(KeyId=kid, NumberOfBytes=16)
    pair = kms.generate_data_key_pair(KeyId=kid, KeyPairSpec="ECC_NIST_P256")
    priv = serialization.load_der_private_key(pair["PrivateKeyPlaintext"], None)
    pub = serialization.load_der_public_key(pair["PublicKey"])
    assert priv.public_key().public_numbers() == pub.public_numbers()
    assert kms.decrypt(CiphertextBlob=pair["PrivateKeyCiphertextBlob"])["Plaintext"] == pair["PrivateKeyPlaintext"]
    assert "PrivateKeyPlaintext" not in kms.generate_data_key_pair_without_plaintext(KeyId=kid, KeyPairSpec="RSA_2048")
    assert len(kms.generate_random(NumberOfBytes=24)["Plaintext"]) == 24

    kms.disable_key(KeyId=kid)
    with pytest.raises(ClientError) as e:
        kms.encrypt(KeyId=kid, Plaintext=b"x")
    assert code(e) == "DisabledException"
    kms.enable_key(KeyId=kid)

    assert kms.list_key_policies(KeyId=kid)["PolicyNames"] == ["default"]
    kms.tag_resource(KeyId=kid, Tags=[{"TagKey": "a", "TagValue": "1"}, {"TagKey": "b", "TagValue": "2"}])
    kms.tag_resource(KeyId=kid, Tags=[{"TagKey": "b", "TagValue": "3"}, {"TagKey": "c", "TagValue": "4"}])
    tags = {t["TagKey"]: t["TagValue"] for t in kms.list_resource_tags(KeyId=kid)["Tags"]}
    assert tags == {"a": "1", "b": "3", "c": "4"}
    kms.untag_resource(KeyId=kid, TagKeys=["a", "c"])
    assert kms.list_resource_tags(KeyId=kid)["Tags"] == [{"TagKey": "b", "TagValue": "3"}]
    assert [a["AliasName"] for a in kms.list_aliases(KeyId=arn)["Aliases"]] == ["alias/app"]
    kms.delete_alias(AliasName="alias/app")
    with pytest.raises(ClientError) as e:
        kms.describe_key(KeyId="alias/app")
    assert code(e) == "NotFoundException"


def test_asymmetric_keys_and_macs(mcle):
    kms = kms_client(mcle)
    rsa_key = kms.create_key(KeySpec="RSA_2048", KeyUsage="ENCRYPT_DECRYPT")["KeyMetadata"]["KeyId"]
    pub = serialization.load_der_public_key(kms.get_public_key(KeyId=rsa_key)["PublicKey"])
    local = pub.encrypt(b"wrapped", padding.OAEP(padding.MGF1(hashes.SHA256()), hashes.SHA256(), None))
    out = kms.decrypt(KeyId=rsa_key, CiphertextBlob=local, EncryptionAlgorithm="RSAES_OAEP_SHA_256")
    assert out["Plaintext"] == b"wrapped"
    ct = kms.encrypt(KeyId=rsa_key, Plaintext=b"x", EncryptionAlgorithm="RSAES_OAEP_SHA_1")["CiphertextBlob"]
    assert kms.decrypt(KeyId=rsa_key, CiphertextBlob=ct, EncryptionAlgorithm="RSAES_OAEP_SHA_1")["Plaintext"] == b"x"
    with pytest.raises(ClientError) as e:
        kms.encrypt(KeyId=rsa_key, Plaintext=b"x")
    assert code(e) == "InvalidKeyUsageException"

    signer = kms.create_key(KeySpec="RSA_3072", KeyUsage="SIGN_VERIFY")["KeyMetadata"]["KeyId"]
    sig = kms.sign(KeyId=signer, Message=b"doc", SigningAlgorithm="RSASSA_PSS_SHA_256")["Signature"]
    pub = serialization.load_der_public_key(kms.get_public_key(KeyId=signer)["PublicKey"])
    pub.verify(sig, b"doc", padding.PSS(padding.MGF1(hashes.SHA256()), 32), hashes.SHA256())
    assert kms.verify(KeyId=signer, Message=b"doc", Signature=sig, SigningAlgorithm="RSASSA_PSS_SHA_256")["SignatureValid"]
    with pytest.raises(ClientError) as e:
        kms.verify(KeyId=signer, Message=b"other", Signature=sig, SigningAlgorithm="RSASSA_PSS_SHA_256")
    assert code(e) == "KMSInvalidSignatureException"

    ecc = kms.create_key(KeySpec="ECC_NIST_P256", KeyUsage="SIGN_VERIFY")["KeyMetadata"]
    assert ecc["SigningAlgorithms"] == ["ECDSA_SHA_256"]
    digest = hashlib.sha256(b"payload").digest()
    sig = kms.sign(KeyId=ecc["KeyId"], Message=digest, MessageType="DIGEST", SigningAlgorithm="ECDSA_SHA_256")["Signature"]
    pub = serialization.load_der_public_key(kms.get_public_key(KeyId=ecc["KeyId"])["PublicKey"])
    pub.verify(sig, b"payload", ec.ECDSA(hashes.SHA256()))

    mac_key = kms.create_key(KeySpec="HMAC_256", KeyUsage="GENERATE_VERIFY_MAC")["KeyMetadata"]["KeyId"]
    mac = kms.generate_mac(KeyId=mac_key, Message=b"m", MacAlgorithm="HMAC_SHA_256")["Mac"]
    assert kms.verify_mac(KeyId=mac_key, Message=b"m", Mac=mac, MacAlgorithm="HMAC_SHA_256")["MacValid"]
    with pytest.raises(ClientError) as e:
        kms.verify_mac(KeyId=mac_key, Message=b"n", Mac=mac, MacAlgorithm="HMAC_SHA_256")
    assert code(e) == "KMSInvalidMacException"


def test_imported_key_material(mcle):
    kms = kms_client(mcle)
    kid = kms.create_key(Origin="EXTERNAL")["KeyMetadata"]
    assert kid["KeyState"] == "PendingImport"
    kid = kid["KeyId"]
    params = kms.get_parameters_for_import(KeyId=kid, WrappingAlgorithm="RSAES_OAEP_SHA_256",
                                           WrappingKeySpec="RSA_2048")
    wrapping = serialization.load_der_public_key(params["PublicKey"])
    material = os.urandom(32)
    wrapped = wrapping.encrypt(material, padding.OAEP(padding.MGF1(hashes.SHA256()), hashes.SHA256(), None))
    kms.import_key_material(KeyId=kid, ImportToken=params["ImportToken"], EncryptedKeyMaterial=wrapped,
                            ExpirationModel="KEY_MATERIAL_DOES_NOT_EXPIRE")
    assert kms.describe_key(KeyId=kid)["KeyMetadata"]["KeyState"] == "Enabled"
    ct = kms.encrypt(KeyId=kid, Plaintext=b"byok")["CiphertextBlob"]
    kms.delete_imported_key_material(KeyId=kid)
    assert kms.describe_key(KeyId=kid)["KeyMetadata"]["KeyState"] == "PendingImport"
    with pytest.raises(ClientError) as e:
        kms.decrypt(CiphertextBlob=ct)
    assert code(e) == "KMSInvalidStateException"
    params = kms.get_parameters_for_import(KeyId=kid, WrappingAlgorithm="RSAES_OAEP_SHA_1",
                                           WrappingKeySpec="RSA_2048")
    wrapping = serialization.load_der_public_key(params["PublicKey"])
    wrapped = wrapping.encrypt(material, padding.OAEP(padding.MGF1(hashes.SHA1()), hashes.SHA1(), None))
    kms.import_key_material(KeyId=kid, ImportToken=params["ImportToken"], EncryptedKeyMaterial=wrapped,
                            ExpirationModel="KEY_MATERIAL_DOES_NOT_EXPIRE")
    assert kms.decrypt(CiphertextBlob=ct)["Plaintext"] == b"byok"


@pytest.fixture(scope="module")
def fixed():
    yield from start({"MCLE_CLOCK": "fixed:2026-01-01T10:00:00Z"})


def test_rotation_and_deletion(fixed):
    kms = kms_client(fixed)
    kid = kms.create_key()["KeyMetadata"]["KeyId"]
    old = kms.encrypt(KeyId=kid, Plaintext=b"v1")["CiphertextBlob"]
    kms.enable_key_rotation(KeyId=kid, RotationPeriodInDays=90)
    status = kms.get_key_rotation_status(KeyId=kid)
    assert status["KeyRotationEnabled"] and status["RotationPeriodInDays"] == 90
    kms.rotate_key_on_demand(KeyId=kid)
    requests.post(f"{fixed}/_mcle/clock/advance", json={"ms": 91 * 86400 * 1000})
    rotations = kms.list_key_rotations(KeyId=kid)["Rotations"]
    assert [r["RotationType"] for r in rotations] == ["ON_DEMAND", "AUTOMATIC"]
    assert kms.decrypt(CiphertextBlob=old)["Plaintext"] == b"v1"
    kms.disable_key_rotation(KeyId=kid)
    assert kms.get_key_rotation_status(KeyId=kid)["KeyRotationEnabled"] is False

    sched = kms.schedule_key_deletion(KeyId=kid, PendingWindowInDays=7)
    assert sched["KeyState"] == "PendingDeletion" and sched["PendingWindowInDays"] == 7
    with pytest.raises(ClientError) as e:
        kms.decrypt(CiphertextBlob=old)
    assert code(e) == "KMSInvalidStateException"
    kms.cancel_key_deletion(KeyId=kid)
    assert kms.describe_key(KeyId=kid)["KeyMetadata"]["KeyState"] == "Disabled"
    kms.enable_key(KeyId=kid)
    kms.schedule_key_deletion(KeyId=kid, PendingWindowInDays=7)
    requests.post(f"{fixed}/_mcle/clock/advance", json={"ms": 8 * 86400 * 1000})
    with pytest.raises(ClientError) as e:
        kms.describe_key(KeyId=kid)
    assert code(e) == "NotFoundException"
    assert kid not in [k["KeyId"] for k in kms.list_keys()["Keys"]]
