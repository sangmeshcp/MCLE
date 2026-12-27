# verifies(L2): aws/iam: CreateSAMLProvider, GetSAMLProvider, UpdateSAMLProvider, DeleteSAMLProvider, ListSAMLProviders, TagSAMLProvider, UntagSAMLProvider, ListSAMLProviderTags
# verifies(L2): aws/iam: UploadServerCertificate, GetServerCertificate, ListServerCertificates, UpdateServerCertificate, DeleteServerCertificate, TagServerCertificate, UntagServerCertificate, ListServerCertificateTags
# verifies(L2): aws/iam: UploadSigningCertificate, ListSigningCertificates, UpdateSigningCertificate, DeleteSigningCertificate
# verifies(L2): aws/iam: UploadSSHPublicKey, GetSSHPublicKey, ListSSHPublicKeys, UpdateSSHPublicKey, DeleteSSHPublicKey
# verifies(L2): aws/iam: CreateVirtualMFADevice, DeleteVirtualMFADevice, EnableMFADevice, DeactivateMFADevice, ResyncMFADevice, GetMFADevice, ListMFADevices, ListVirtualMFADevices
# verifies(L2): aws/iam: TagMFADevice, UntagMFADevice, ListMFADeviceTags, DeleteUser
# verifies(L2): aws/sts: GetSessionToken, AssumeRole
import base64
import datetime
import hashlib
import hmac
import json
import struct
import time

import boto3
import pytest
from botocore.exceptions import ClientError
from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import rsa
from cryptography.x509.oid import NameOID

from conftest import start


def client(url, name, key="test", secret="test", token=None):
    return boto3.client(name, endpoint_url=url, region_name="us-east-1", aws_access_key_id=key,
                        aws_secret_access_key=secret, aws_session_token=token)


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


@pytest.fixture
def iam(sandbox):
    url, sb = sandbox
    return client(url, "iam", sb["access_key"], "x")


def certificate(name="mcle.test"):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    subject = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, name)])
    start_at = datetime.datetime(2026, 1, 1, tzinfo=datetime.timezone.utc)
    cert = (x509.CertificateBuilder().subject_name(subject).issuer_name(subject)
            .public_key(key.public_key()).serial_number(x509.random_serial_number())
            .not_valid_before(start_at).not_valid_after(start_at.replace(year=2031))
            .sign(key, hashes.SHA256()))
    pem = cert.public_bytes(serialization.Encoding.PEM).decode()
    private = key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                                serialization.NoEncryption()).decode()
    return pem, private, key


def metadata(extra=""):
    return ('<?xml version="1.0"?><md:EntityDescriptor xmlns:md="urn:oasis:names:tc:SAML:2.0:metadata" '
            f'entityID="https://idp.example.com"{extra}>' + "<!-- pad -->" * 100 + "</md:EntityDescriptor>")


def test_saml_providers(iam):
    made = iam.create_saml_provider(Name="corp", SAMLMetadataDocument=metadata(),
                                    Tags=[{"Key": "a", "Value": "1"}])
    arn = made["SAMLProviderArn"]
    assert arn == "arn:aws:iam::000000000000:saml-provider/corp"
    assert code(iam.create_saml_provider, Name="corp", SAMLMetadataDocument=metadata()) == "EntityAlreadyExists"
    assert code(iam.create_saml_provider, Name="bad", SAMLMetadataDocument="x" * 1200) == "InvalidInput"
    got = iam.get_saml_provider(SAMLProviderArn=arn)
    assert got["SAMLMetadataDocument"] == metadata() and got["ValidUntil"].year > 2100
    assert [p["Arn"] for p in iam.list_saml_providers()["SAMLProviderList"]] == [arn]

    dated = metadata(' validUntil="2030-06-01T00:00:00Z"')
    iam.update_saml_provider(SAMLProviderArn=arn, SAMLMetadataDocument=dated)
    assert iam.get_saml_provider(SAMLProviderArn=arn)["ValidUntil"].year == 2030
    iam.tag_saml_provider(SAMLProviderArn=arn, Tags=[{"Key": "b", "Value": "2"}])
    iam.untag_saml_provider(SAMLProviderArn=arn, TagKeys=["a"])
    assert iam.list_saml_provider_tags(SAMLProviderArn=arn)["Tags"] == [{"Key": "b", "Value": "2"}]
    iam.delete_saml_provider(SAMLProviderArn=arn)
    assert code(iam.get_saml_provider, SAMLProviderArn=arn) == "NoSuchEntity"


def test_server_certificates(iam):
    pem, private, _ = certificate()
    args = {"ServerCertificateName": "web", "CertificateBody": pem, "PrivateKey": private, "Path": "/x/"}
    meta = iam.upload_server_certificate(**args)["ServerCertificateMetadata"]
    assert meta["Arn"] == "arn:aws:iam::000000000000:server-certificate/x/web"
    assert meta["Expiration"].year == 2031 and meta["ServerCertificateId"].startswith("ASCA")
    assert code(iam.upload_server_certificate, **args) == "EntityAlreadyExists"
    assert code(iam.upload_server_certificate, **{**args, "ServerCertificateName": "b",
                                                  "CertificateBody": "nonsense"}) == "MalformedCertificate"

    got = iam.get_server_certificate(ServerCertificateName="web")
    assert got["ServerCertificate"]["CertificateBody"] == pem.strip()
    assert "PRIVATE KEY" not in json.dumps(got, default=str)
    iam.tag_server_certificate(ServerCertificateName="web", Tags=[{"Key": "k", "Value": "v"}])
    assert iam.list_server_certificate_tags(ServerCertificateName="web")["Tags"] == [{"Key": "k", "Value": "v"}]
    iam.untag_server_certificate(ServerCertificateName="web", TagKeys=["k"])
    assert iam.list_server_certificate_tags(ServerCertificateName="web")["Tags"] == []

    iam.update_server_certificate(ServerCertificateName="web", NewServerCertificateName="web2", NewPath="/")
    assert code(iam.get_server_certificate, ServerCertificateName="web") == "NoSuchEntity"
    assert [c["Arn"] for c in iam.list_server_certificates()["ServerCertificateMetadataList"]] == [
        "arn:aws:iam::000000000000:server-certificate/web2"]
    assert iam.get_account_summary()["SummaryMap"]["ServerCertificates"] == 1
    iam.delete_server_certificate(ServerCertificateName="web2")
    assert code(iam.delete_server_certificate, ServerCertificateName="web2") == "NoSuchEntity"


def test_signing_certificates(iam):
    iam.create_user(UserName="ann")
    first, second, third = (certificate()[0] for _ in range(3))
    cert = iam.upload_signing_certificate(UserName="ann", CertificateBody=first)["Certificate"]
    assert cert["Status"] == "Active" and cert["UserName"] == "ann"
    assert code(iam.upload_signing_certificate, UserName="ann", CertificateBody=first) == "DuplicateCertificate"
    assert code(iam.upload_signing_certificate, UserName="ann", CertificateBody="no") == "MalformedCertificate"
    iam.upload_signing_certificate(UserName="ann", CertificateBody=second)
    assert code(iam.upload_signing_certificate, UserName="ann", CertificateBody=third) == "LimitExceeded"

    cid = cert["CertificateId"]
    iam.update_signing_certificate(UserName="ann", CertificateId=cid, Status="Inactive")
    listed = iam.list_signing_certificates(UserName="ann")["Certificates"]
    assert [c["Status"] for c in listed] == ["Inactive", "Active"]
    assert code(iam.delete_user, UserName="ann") == "DeleteConflict"
    for c in listed:
        iam.delete_signing_certificate(UserName="ann", CertificateId=c["CertificateId"])
    assert code(iam.delete_signing_certificate, UserName="ann", CertificateId=cid) == "NoSuchEntity"
    iam.delete_user(UserName="ann")


def test_ssh_public_keys(iam):
    iam.create_user(UserName="ann")
    key = certificate()[2].public_key()
    ssh = key.public_bytes(serialization.Encoding.OpenSSH, serialization.PublicFormat.OpenSSH).decode()
    pem = key.public_bytes(serialization.Encoding.PEM, serialization.PublicFormat.SubjectPublicKeyInfo).decode()

    made = iam.upload_ssh_public_key(UserName="ann", SSHPublicKeyBody=ssh + " ann@host")["SSHPublicKey"]
    kid = made["SSHPublicKeyId"]
    blob = base64.b64decode(ssh.split()[1])
    assert made["Fingerprint"] == ":".join(f"{b:02x}" for b in hashlib.md5(blob).digest())
    assert kid.startswith("APKA") and made["Status"] == "Active"
    assert code(iam.upload_ssh_public_key, UserName="ann", SSHPublicKeyBody=pem) == "DuplicateSSHPublicKey"
    assert code(iam.upload_ssh_public_key, UserName="ann",
                SSHPublicKeyBody="ssh-ed25519 AAAA") == "UnrecognizedPublicKeyEncoding"
    small = rsa.generate_private_key(public_exponent=65537, key_size=1024).public_key().public_bytes(
        serialization.Encoding.OpenSSH, serialization.PublicFormat.OpenSSH).decode()
    assert code(iam.upload_ssh_public_key, UserName="ann", SSHPublicKeyBody=small) == "InvalidPublicKey"

    as_pem = iam.get_ssh_public_key(UserName="ann", SSHPublicKeyId=kid, Encoding="PEM")["SSHPublicKey"]
    assert as_pem["SSHPublicKeyBody"].strip() == pem.strip()
    as_ssh = iam.get_ssh_public_key(UserName="ann", SSHPublicKeyId=kid, Encoding="SSH")["SSHPublicKey"]
    assert as_ssh["SSHPublicKeyBody"] == ssh + " ann@host"
    iam.update_ssh_public_key(UserName="ann", SSHPublicKeyId=kid, Status="Inactive")
    assert [(k["SSHPublicKeyId"], k["Status"]) for k in iam.list_ssh_public_keys(UserName="ann")["SSHPublicKeys"]] \
        == [(kid, "Inactive")]
    # The keys move with the user.
    iam.update_user(UserName="ann", NewUserName="ada")
    assert iam.list_ssh_public_keys(UserName="ada")["SSHPublicKeys"][0]["UserName"] == "ada"
    iam.delete_ssh_public_key(UserName="ada", SSHPublicKeyId=kid)
    assert code(iam.get_ssh_public_key, UserName="ada", SSHPublicKeyId=kid, Encoding="SSH") == "NoSuchEntity"


def totp(seed, at):
    digest = hmac.new(base64.b32decode(seed + b"=" * (-len(seed) % 8)), struct.pack(">Q", at // 30),
                      hashlib.sha1).digest()
    offset = digest[-1] & 15
    return f"{(struct.unpack('>I', digest[offset:offset + 4])[0] & 0x7fffffff) % 1000000:06}"


def pair(seed, steps=0):
    now = int(time.time()) + steps * 30
    return {"AuthenticationCode1": totp(seed, now - 30), "AuthenticationCode2": totp(seed, now)}


def wrong(seed):
    """A code the device does not show near now."""
    near = {totp(seed, int(time.time()) + s * 30) for s in range(-3, 4)}
    return next(c for c in (f"{n:06}" for n in range(10)) if c not in near)


def test_virtual_mfa_devices(iam):
    iam.create_user(UserName="ann")
    device = iam.create_virtual_mfa_device(VirtualMFADeviceName="phone", Tags=[{"Key": "a", "Value": "1"}])[
        "VirtualMFADevice"]
    serial, seed = device["SerialNumber"], device["Base32StringSeed"]
    assert serial == "arn:aws:iam::000000000000:mfa/phone" and len(seed) == 32
    assert code(iam.create_virtual_mfa_device, VirtualMFADeviceName="phone") == "EntityAlreadyExists"
    listed = iam.list_virtual_mfa_devices(AssignmentStatus="Unassigned")["VirtualMFADevices"]
    assert listed == [{"SerialNumber": serial}], "the seed is only returned at creation"

    bad = {"AuthenticationCode1": wrong(seed), "AuthenticationCode2": wrong(seed)}
    assert code(iam.enable_mfa_device, UserName="ann", SerialNumber=serial, **bad) == "InvalidAuthenticationCode"
    iam.enable_mfa_device(UserName="ann", SerialNumber=serial, **pair(seed))
    assert code(iam.enable_mfa_device, UserName="ann", SerialNumber=serial,
                **pair(seed)) == "EntityAlreadyExists"
    assert [d["SerialNumber"] for d in iam.list_mfa_devices(UserName="ann")["MFADevices"]] == [serial]
    assert iam.get_mfa_device(SerialNumber=serial)["UserName"] == "ann"
    assigned = iam.list_virtual_mfa_devices(AssignmentStatus="Assigned")["VirtualMFADevices"]
    assert assigned[0]["User"]["UserName"] == "ann" and "Base32StringSeed" not in assigned[0]
    assert code(iam.delete_virtual_mfa_device, SerialNumber=serial) == "DeleteConflict"
    assert code(iam.delete_user, UserName="ann") == "DeleteConflict"

    iam.tag_mfa_device(SerialNumber=serial, Tags=[{"Key": "b", "Value": "2"}])
    iam.untag_mfa_device(SerialNumber=serial, TagKeys=["a"])
    assert iam.list_mfa_device_tags(SerialNumber=serial)["Tags"] == [{"Key": "b", "Value": "2"}]

    # A device whose clock is an hour ahead is brought back by resynchronising.
    assert code(iam.resync_mfa_device, UserName="ann", SerialNumber=serial, **bad) == "InvalidAuthenticationCode"
    iam.resync_mfa_device(UserName="ann", SerialNumber=serial, **pair(seed, steps=120))

    iam.deactivate_mfa_device(UserName="ann", SerialNumber=serial)
    assert iam.list_mfa_devices(UserName="ann")["MFADevices"] == []
    assert code(iam.deactivate_mfa_device, UserName="ann", SerialNumber=serial) == "NoSuchEntity"
    iam.delete_virtual_mfa_device(SerialNumber=serial)
    iam.delete_user(UserName="ann")


@pytest.fixture(scope="module")
def enforced():
    yield from start({"MCLE_IAM": "enforce"})


def test_mfa_in_sts_and_policy_conditions(enforced):
    iam = client(enforced, "iam")
    iam.create_user(UserName="ann")
    iam.put_user_policy(UserName="ann", PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [
            {"Effect": "Allow", "Action": ["sts:*", "sqs:ListQueues"], "Resource": "*"},
            {"Effect": "Deny", "Action": "sqs:ListQueues", "Resource": "*",
             "Condition": {"BoolIfExists": {"aws:MultiFactorAuthPresent": "false"}}}]}))
    role = iam.create_role(RoleName="r", AssumeRolePolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Principal": {"AWS": "*"},
                                                "Action": "sts:AssumeRole"}]}))["Role"]["Arn"]
    iam.put_role_policy(RoleName="r", PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [
            {"Effect": "Allow", "Action": "sqs:ListQueues", "Resource": "*",
             "Condition": {"Bool": {"aws:MultiFactorAuthPresent": "true"}}}]}))
    device = iam.create_virtual_mfa_device(VirtualMFADeviceName="ann")["VirtualMFADevice"]
    serial, seed = device["SerialNumber"], device["Base32StringSeed"]
    iam.enable_mfa_device(UserName="ann", SerialNumber=serial, **pair(seed))
    key = iam.create_access_key(UserName="ann")["AccessKey"]
    ann = client(enforced, "sts", key["AccessKeyId"], key["SecretAccessKey"])

    def session(creds, service="sqs"):
        return client(enforced, service, creds["AccessKeyId"], creds["SecretAccessKey"], creds["SessionToken"])

    plain = ann.get_session_token()["Credentials"]
    assert code(session(plain).list_queues) == "AccessDenied"
    assert code(ann.get_session_token, SerialNumber=serial, TokenCode=wrong(seed)) == "AccessDenied"
    assert code(ann.get_session_token, SerialNumber=serial + "x",
                TokenCode=totp(seed, int(time.time()))) == "AccessDenied"

    strong = ann.get_session_token(SerialNumber=serial, TokenCode=totp(seed, int(time.time())))["Credentials"]
    session(strong).list_queues()
    chained = session(strong, "sts").assume_role(RoleArn=role, RoleSessionName="s1")["Credentials"]
    session(chained).list_queues()
    direct = ann.assume_role(RoleArn=role, RoleSessionName="s2", SerialNumber=serial,
                             TokenCode=totp(seed, int(time.time())))["Credentials"]
    session(direct).list_queues()
    without = ann.assume_role(RoleArn=role, RoleSessionName="s3")["Credentials"]
    assert code(session(without).list_queues) == "AccessDenied"
    assert code(ann.assume_role, RoleArn=role, RoleSessionName="s4", SerialNumber=serial,
                TokenCode=wrong(seed)) == "AccessDenied"
