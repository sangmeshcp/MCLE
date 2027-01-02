# verifies(L2): aws/kms: ReplicateKey, UpdatePrimaryRegion, DeriveSharedSecret
"""Multi-Region keys and key agreement over boto3."""
import boto3
import pytest
from botocore.exceptions import ClientError


def client(mcle, region="us-east-1"):
    return boto3.client("kms", endpoint_url=mcle, region_name=region,
                        aws_access_key_id="test", aws_secret_access_key="test")


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_replicas_share_the_key(mcle):
    east, west = client(mcle), client(mcle, "eu-west-1")
    made = east.create_key(MultiRegion=True)["KeyMetadata"]
    key = made["KeyId"]
    assert key.startswith("mrk-") and made["MultiRegionConfiguration"]["MultiRegionKeyType"] == "PRIMARY"
    before = east.encrypt(KeyId=key, Plaintext=b"one")["CiphertextBlob"]
    assert code(east.replicate_key, KeyId=key, ReplicaRegion="us-east-1") == "AlreadyExistsException"
    replica = east.replicate_key(KeyId=key, ReplicaRegion="eu-west-1", Description="copy")["ReplicaKeyMetadata"]
    assert replica["KeyId"] == key and ":eu-west-1:" in replica["Arn"]
    assert replica["MultiRegionConfiguration"]["MultiRegionKeyType"] == "REPLICA"
    assert west.decrypt(CiphertextBlob=before)["Plaintext"] == b"one"
    after = west.encrypt(KeyId=key, Plaintext=b"two")["CiphertextBlob"]
    assert east.decrypt(CiphertextBlob=after)["Plaintext"] == b"two"
    assert east.describe_key(KeyId=key)["KeyMetadata"]["MultiRegionConfiguration"]["ReplicaKeys"][0]["Region"] == "eu-west-1"
    assert code(west.replicate_key, KeyId=key, ReplicaRegion="ap-south-1") == "UnsupportedOperationException"
    assert code(west.enable_key_rotation, KeyId=key) == "UnsupportedOperationException"
    east.enable_key_rotation(KeyId=key)
    assert west.get_key_rotation_status(KeyId=key)["KeyRotationEnabled"]
    east.rotate_key_on_demand(KeyId=key)
    rotated = east.encrypt(KeyId=key, Plaintext=b"three")["CiphertextBlob"]
    assert west.decrypt(CiphertextBlob=rotated)["Plaintext"] == b"three"

    west.disable_key(KeyId=key)
    assert code(west.decrypt, CiphertextBlob=before) == "DisabledException"
    assert east.decrypt(CiphertextBlob=before)["Plaintext"] == b"one"
    west.enable_key(KeyId=key)

    east.update_primary_region(KeyId=key, PrimaryRegion="eu-west-1")
    assert west.describe_key(KeyId=key)["KeyMetadata"]["MultiRegionConfiguration"]["MultiRegionKeyType"] == "PRIMARY"
    scheduled = west.schedule_key_deletion(KeyId=key, PendingWindowInDays=7)
    assert scheduled["KeyState"] == "PendingReplicaDeletion"
    west.cancel_key_deletion(KeyId=key)
    single = east.create_key()["KeyMetadata"]["KeyId"]
    assert code(east.replicate_key, KeyId=single, ReplicaRegion="eu-west-1") == "UnsupportedOperationException"


def test_shared_secret_matches_the_peer(mcle):
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric import ec

    kms = client(mcle)
    made = kms.create_key(KeySpec="ECC_NIST_P256", KeyUsage="KEY_AGREEMENT")["KeyMetadata"]
    assert made["KeyAgreementAlgorithms"] == ["ECDH"]
    key = made["KeyId"]
    mine = ec.generate_private_key(ec.SECP256R1())
    der = mine.public_key().public_bytes(serialization.Encoding.DER,
                                         serialization.PublicFormat.SubjectPublicKeyInfo)
    derived = kms.derive_shared_secret(KeyId=key, KeyAgreementAlgorithm="ECDH", PublicKey=der)
    theirs = serialization.load_der_public_key(kms.get_public_key(KeyId=key)["PublicKey"])
    assert derived["SharedSecret"] == mine.exchange(ec.ECDH(), theirs)
    assert code(kms.derive_shared_secret, KeyId=key, KeyAgreementAlgorithm="ECDH",
                PublicKey=b"junk") == "ValidationException"
    assert code(kms.derive_shared_secret, KeyId=key, KeyAgreementAlgorithm="ECDH",
                PublicKey=der, DryRun=True) == "DryRunOperationException"
    other = kms.create_key()["KeyMetadata"]["KeyId"]
    assert code(kms.derive_shared_secret, KeyId=other, KeyAgreementAlgorithm="ECDH",
                PublicKey=der) == "InvalidKeyUsageException"
    assert code(kms.create_key, KeySpec="ECC_NIST_P384", KeyUsage="KEY_AGREEMENT") == "ValidationException"
