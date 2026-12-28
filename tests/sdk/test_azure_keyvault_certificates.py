# verifies(L2): azure/keyvaultdata: CreateCertificate, ImportCertificate, MergeCertificate, GetCertificate, GetCurrentCertificate, GetCertificates, UpdateCurrentCertificate, GetCertificateVersions, UpdateCertificate
# verifies(L2): azure/keyvaultdata: GetCertificatePolicy, UpdateCertificatePolicy, GetCertificateOperation, UpdateCertificateOperation, DeleteCertificateOperation
# verifies(L2): azure/keyvaultdata: DeleteCertificate, GetDeletedCertificate, GetDeletedCertificates, RecoverDeletedCertificate, PurgeDeletedCertificate
# verifies(L2): azure/keyvaultdata: SetCertificateIssuer, GetCertificateIssuer, GetCertificateIssuers, UpdateCertificateIssuer, DeleteCertificateIssuer
# verifies(L2): azure/keyvaultdata: BackupSecret, RestoreSecret, BackupKey, RestoreKey, BackupCertificate, RestoreCertificate
import base64
import datetime
import hashlib
import time

import pytest
from azure.core.credentials import AccessToken
from azure.core.exceptions import HttpResponseError, ResourceExistsError, ResourceNotFoundError
from azure.keyvault.certificates import (
    CertificateClient, CertificateContentType, CertificatePolicy, WellKnownIssuerNames,
)
from azure.keyvault.keys import KeyClient
from azure.keyvault.keys.crypto import CryptographyClient, SignatureAlgorithm
from azure.keyvault.secrets import SecretClient
from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import rsa
from cryptography.hazmat.primitives.serialization import pkcs12
from cryptography.x509.oid import NameOID


class _Token:
    def get_token(self, *args, **kwargs):
        return AccessToken("e30.eyJvaWQiOiJ0ZXN0In0.", int(time.time()) + 3600)

    def get_token_info(self, *args, **kwargs):
        return self.get_token()


def _clients(mcle_https):
    url, bundle = mcle_https
    kw = dict(connection_verify=bundle, verify_challenge_resource=False)
    return (CertificateClient(url, _Token(), **kw), KeyClient(url, _Token(), **kw),
            SecretClient(url, _Token(), **kw), kw)


def _policy(**kw):
    kw.setdefault("subject", "CN=app.example.com,O=Example")
    return CertificatePolicy(issuer_name=WellKnownIssuerNames.self, **kw)


def test_self_signed_certificate_with_its_key_and_secret(mcle_https):
    certs, keys, secrets, kw = _clients(mcle_https)
    policy = _policy(san_dns_names=["app.example.com"], validity_in_months=6)
    made = certs.begin_create_certificate("tls", policy, tags={"a": "1"}).result()
    cer = x509.load_der_x509_certificate(bytes(made.cer))
    assert cer.subject.get_attributes_for_oid(NameOID.COMMON_NAME)[0].value == "app.example.com"
    san = cer.extensions.get_extension_for_class(x509.SubjectAlternativeName).value
    assert san.get_values_for_type(x509.DNSName) == ["app.example.com"]
    cer.verify_directly_issued_by(cer)
    assert bytes(made.properties.x509_thumbprint) == hashlib.sha1(bytes(made.cer)).digest()

    pfx = base64.b64decode(secrets.get_secret("tls").value)
    private, leaf, _ = pkcs12.load_key_and_certificates(pfx, None)
    assert leaf.public_bytes(serialization.Encoding.DER) == bytes(made.cer)
    assert private.public_key().public_numbers() == cer.public_key().public_numbers()
    assert secrets.get_secret("tls").properties.content_type == "application/x-pkcs12"

    key = keys.get_key("tls")
    assert key.properties.managed
    crypto = CryptographyClient(key.id, _Token(), **kw)
    digest = hashlib.sha256(b"doc").digest()
    signature = crypto.sign(SignatureAlgorithm.rs256, digest).signature
    assert crypto.verify(SignatureAlgorithm.rs256, digest, signature).is_valid
    with pytest.raises(HttpResponseError):
        keys.begin_delete_key("tls").result()
    with pytest.raises(HttpResponseError):
        secrets.set_secret("tls", "x")

    assert certs.get_certificate_policy("tls").validity_in_months == 6
    certs.update_certificate_policy("tls", CertificatePolicy(validity_in_months=3))
    assert certs.get_certificate_policy("tls").validity_in_months == 3
    again = certs.begin_create_certificate("tls", certs.get_certificate_policy("tls")).result()
    assert again.properties.version != made.properties.version
    assert len(list(certs.list_properties_of_certificate_versions("tls"))) == 2
    assert [c.name for c in certs.list_properties_of_certificates()] == ["tls"]
    old = certs.get_certificate_version("tls", made.properties.version)
    assert old.cer == made.cer
    updated = certs.update_certificate_properties("tls", enabled=False, tags={"b": "2"})
    assert updated.properties.enabled is False and updated.properties.tags == {"b": "2"}
    assert certs.get_certificate_operation("tls").status == "completed"


def test_ec_certificate_in_pem(mcle_https):
    certs, _, secrets, _ = _clients(mcle_https)
    policy = _policy(key_type="EC", key_curve_name="P-256",
                     content_type=CertificateContentType.pem)
    made = certs.begin_create_certificate("eccert", policy).result()
    pem = secrets.get_secret("eccert").value.encode()
    key = serialization.load_pem_private_key(pem, None)
    cer = x509.load_der_x509_certificate(bytes(made.cer))
    assert key.public_key().public_numbers() == cer.public_key().public_numbers()


def test_merge_a_signed_request_and_import(mcle_https):
    certs, _, secrets, _ = _clients(mcle_https)
    policy = CertificatePolicy(issuer_name=WellKnownIssuerNames.unknown, subject="CN=signed")
    poller = certs.begin_create_certificate("signed", policy)
    pending = certs.get_certificate_operation("signed")
    assert pending.status == "inProgress"
    csr = x509.load_der_x509_csr(bytes(pending.csr))

    ca_key = rsa.generate_private_key(65537, 2048)
    ca = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "test-ca")])
    now = datetime.datetime.now(datetime.timezone.utc)
    leaf = (x509.CertificateBuilder().subject_name(csr.subject).issuer_name(ca)
            .public_key(csr.public_key()).serial_number(7).not_valid_before(now)
            .not_valid_after(now + datetime.timedelta(days=30)).sign(ca_key, hashes.SHA256()))
    der = leaf.public_bytes(serialization.Encoding.DER)
    merged = certs.merge_certificate("signed", [der])
    assert bytes(merged.cer) == der
    poller.wait(timeout=1)

    # A PEM certificate with its key, and the unencrypted PFX another vault hands out.
    pem = secrets.get_secret("signed").value
    imported = certs.import_certificate("copy", base64.b64decode(pem))
    assert bytes(imported.cer) == der
    assert imported.policy.subject == "CN=signed"
    own = rsa.generate_private_key(65537, 2048)
    cert = (x509.CertificateBuilder().subject_name(ca).issuer_name(ca).public_key(own.public_key())
            .serial_number(1).not_valid_before(now).not_valid_after(now + datetime.timedelta(days=1))
            .sign(own, hashes.SHA256()))
    text = own.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                             serialization.NoEncryption()) + cert.public_bytes(serialization.Encoding.PEM)
    as_pem = CertificatePolicy(content_type=CertificateContentType.pem)
    assert certs.import_certificate("pem", text, policy=as_pem).name == "pem"
    with pytest.raises(HttpResponseError):
        encrypted = pkcs12.serialize_key_and_certificates(
            b"x", own, cert, None, serialization.BestAvailableEncryption(b"pw"))
        certs.import_certificate("locked", encrypted, password="pw")


def test_cancel_and_delete_a_pending_certificate_and_issuers(mcle_https):
    certs, _, _, _ = _clients(mcle_https)
    certs.begin_create_certificate(
        "waiting", CertificatePolicy(issuer_name=WellKnownIssuerNames.unknown, subject="CN=w"))
    assert certs.cancel_certificate_operation("waiting").status == "cancelled"
    certs.delete_certificate_operation("waiting")
    with pytest.raises(ResourceNotFoundError):
        certs.get_certificate_operation("waiting")

    certs.create_issuer("ca", "DigiCert", account_id="me", password="secret")
    assert certs.get_issuer("ca").provider == "DigiCert"
    certs.update_issuer("ca", account_id="you")
    assert certs.get_issuer("ca").account_id == "you"
    assert [i.name for i in certs.list_properties_of_issuers()] == ["ca"]
    certs.delete_issuer("ca")
    with pytest.raises(ResourceNotFoundError):
        certs.get_issuer("ca")


def test_deleted_certificates_and_backups(mcle_https):
    certs, keys, secrets, _ = _clients(mcle_https)
    made = certs.begin_create_certificate("gonecert", _policy()).result()
    blob = certs.backup_certificate("gonecert")
    certs.begin_delete_certificate("gonecert").result()
    assert certs.get_deleted_certificate("gonecert").name == "gonecert"
    assert [c.name for c in certs.list_deleted_certificates()] == ["gonecert"]
    with pytest.raises(ResourceNotFoundError):
        secrets.get_secret("gonecert")
    with pytest.raises(ResourceExistsError):
        certs.restore_certificate_backup(blob)
    certs.begin_recover_deleted_certificate("gonecert").result()
    assert secrets.get_secret("gonecert").value
    certs.begin_delete_certificate("gonecert").result()
    certs.purge_deleted_certificate("gonecert")
    restored = certs.restore_certificate_backup(blob)
    assert restored.cer == made.cer
    assert keys.get_key("gonecert").properties.managed
    assert secrets.get_secret("gonecert").value

    secrets.set_secret("s", "one")
    secrets.set_secret("s", "two")
    saved = secrets.backup_secret("s")
    secrets.begin_delete_secret("s").result()
    secrets.purge_deleted_secret("s")
    assert secrets.restore_secret_backup(saved).name == "s"
    assert secrets.get_secret("s").value == "two"
    assert len(list(secrets.list_properties_of_secret_versions("s"))) == 2

    key = keys.create_rsa_key("k")
    saved = keys.backup_key("k")
    keys.begin_delete_key("k").result()
    keys.purge_deleted_key("k")
    assert keys.restore_key_backup(saved).key.n == key.key.n
    with pytest.raises(HttpResponseError):
        keys.restore_key_backup(b"not a backup")
