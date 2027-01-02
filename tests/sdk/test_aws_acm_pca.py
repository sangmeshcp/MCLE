# verifies(L2): aws/acm-pca: CreateCertificateAuthority, DescribeCertificateAuthority, ListCertificateAuthorities
# verifies(L2): aws/acm-pca: UpdateCertificateAuthority, DeleteCertificateAuthority, RestoreCertificateAuthority
# verifies(L2): aws/acm-pca: TagCertificateAuthority, UntagCertificateAuthority, ListTags
# verifies(L2): aws/acm-pca: CreatePermission, DeletePermission, ListPermissions, GetCertificateAuthorityCsr
# verifies(L2): aws/acm-pca: GetCertificateAuthorityCertificate, ImportCertificateAuthorityCertificate
# verifies(L2): aws/acm-pca: IssueCertificate, GetCertificate, RevokeCertificate
"""AWS Private CA over boto3; openssl checks what the authorities sign."""
import shutil
import subprocess

import pytest
from botocore.exceptions import ClientError

from test_aws_iam_resources import client

openssl = pytest.mark.skipif(not shutil.which("openssl"), reason="needs openssl")


def run(*args):
    return subprocess.run(["openssl", *args], check=True, capture_output=True, text=True).stdout


def code(error):
    return error.value.response["Error"]["Code"]


def authority(pca, kind, name, key="EC_prime256v1", signing="SHA256WITHECDSA"):
    return pca.create_certificate_authority(
        CertificateAuthorityType=kind,
        CertificateAuthorityConfiguration={
            "KeyAlgorithm": key, "SigningAlgorithm": signing,
            "Subject": {"Country": "US", "Organization": "Example", "CommonName": name}},
    )["CertificateAuthorityArn"]


def activate(pca, ca, template, by=None, signing="SHA256WITHECDSA"):
    csr = pca.get_certificate_authority_csr(CertificateAuthorityArn=ca)["Csr"]
    issuer = by or ca
    cert_arn = pca.issue_certificate(
        CertificateAuthorityArn=issuer, Csr=csr, SigningAlgorithm=signing,
        TemplateArn=f"arn:aws:acm-pca:::template/{template}",
        Validity={"Type": "YEARS", "Value": 5 if by is None else 4})["CertificateArn"]
    got = pca.get_certificate(CertificateAuthorityArn=issuer, CertificateArn=cert_arn)
    chain = {"CertificateChain": got["CertificateChain"]} if by else {}
    pca.import_certificate_authority_certificate(
        CertificateAuthorityArn=ca, Certificate=got["Certificate"], **chain)
    return got["Certificate"]


@openssl
@pytest.mark.parametrize("key,signing", [("EC_prime256v1", "SHA256WITHECDSA"), ("RSA_2048", "SHA384WITHRSA")])
def test_a_chain_of_authorities_issues_certificates(mcle, tmp_path, key, signing):
    pca = client(mcle, "acm-pca")
    root = authority(pca, "ROOT", "root", key, signing)
    assert pca.describe_certificate_authority(CertificateAuthorityArn=root)[
        "CertificateAuthority"]["Status"] == "PENDING_CERTIFICATE"
    root_pem = activate(pca, root, "RootCACertificate/V1", signing=signing)
    sub = authority(pca, "SUBORDINATE", "issuing")
    sub_pem = activate(pca, sub, "SubordinateCACertificate_PathLen0/V1", by=root, signing=signing)

    for name, value in [("root.pem", root_pem), ("sub.pem", sub_pem)]:
        (tmp_path / name).write_text(value)
    run("req", "-new", "-newkey", "rsa:2048", "-nodes", "-keyout", str(tmp_path / "k.pem"),
        "-out", str(tmp_path / "leaf.csr"), "-subj", "/CN=app.example.com/O=Example",
        "-addext", "subjectAltName=DNS:app.example.com,IP:10.0.0.1")
    csr = (tmp_path / "leaf.csr").read_bytes()
    issued = pca.issue_certificate(CertificateAuthorityArn=sub, Csr=csr, SigningAlgorithm="SHA256WITHECDSA",
                                   Validity={"Type": "DAYS", "Value": 30}, IdempotencyToken="once")
    again = pca.issue_certificate(CertificateAuthorityArn=sub, Csr=csr, SigningAlgorithm="SHA256WITHECDSA",
                                  Validity={"Type": "DAYS", "Value": 30}, IdempotencyToken="once")
    assert again["CertificateArn"] == issued["CertificateArn"]
    got = pca.get_certificate(CertificateAuthorityArn=sub, CertificateArn=issued["CertificateArn"])
    (tmp_path / "leaf.pem").write_text(got["Certificate"])
    run("verify", "-x509_strict", "-purpose", "sslserver", "-CAfile", str(tmp_path / "root.pem"),
        "-untrusted", str(tmp_path / "sub.pem"), str(tmp_path / "leaf.pem"))
    text = run("x509", "-in", str(tmp_path / "leaf.pem"), "-noout", "-text")
    assert "DNS:app.example.com, IP Address:10.0.0.1" in text and "CA:FALSE" in text

    serial = issued["CertificateArn"].rsplit("/", 1)[1]
    pca.revoke_certificate(CertificateAuthorityArn=sub, CertificateSerial=serial,
                           RevocationReason="KEY_COMPROMISE")
    with pytest.raises(ClientError) as e:
        pca.revoke_certificate(CertificateAuthorityArn=sub, CertificateSerial=serial,
                               RevocationReason="KEY_COMPROMISE")
    assert code(e) == "RequestAlreadyProcessedException"
    # A path length of 0 allows no further authority.
    with pytest.raises(ClientError) as e:
        pca.issue_certificate(
            CertificateAuthorityArn=sub, Csr=csr, SigningAlgorithm="SHA256WITHECDSA",
            TemplateArn="arn:aws:acm-pca:::template/SubordinateCACertificate_PathLen0/V1",
            Validity={"Type": "DAYS", "Value": 30})
    assert code(e) == "InvalidArgsException"
    # A certificate for another key is not the authority's.
    other = authority(pca, "SUBORDINATE", "other")
    with pytest.raises(ClientError) as e:
        pca.import_certificate_authority_certificate(
            CertificateAuthorityArn=other, Certificate=sub_pem, CertificateChain=root_pem)
    assert code(e) == "CertificateMismatchException"


def test_lifecycle_tags_and_permissions(mcle):
    pca = client(mcle, "acm-pca")
    ca = authority(pca, "ROOT", "life")
    listed = pca.list_certificate_authorities(MaxResults=1000)["CertificateAuthorities"]
    assert ca in [c["Arn"] for c in listed]
    with pytest.raises(ClientError) as e:
        pca.get_certificate_authority_certificate(CertificateAuthorityArn=ca)
    assert code(e) == "InvalidStateException"
    pca.tag_certificate_authority(CertificateAuthorityArn=ca, Tags=[{"Key": "a", "Value": "1"},
                                                                    {"Key": "b", "Value": "2"}])
    pca.untag_certificate_authority(CertificateAuthorityArn=ca, Tags=[{"Key": "a"}])
    assert pca.list_tags(CertificateAuthorityArn=ca)["Tags"] == [{"Key": "b", "Value": "2"}]
    actions = ["IssueCertificate", "GetCertificate", "ListPermissions"]
    pca.create_permission(CertificateAuthorityArn=ca, Principal="acm.amazonaws.com", Actions=actions)
    assert pca.list_permissions(CertificateAuthorityArn=ca)["Permissions"][0]["Actions"] == actions
    pca.delete_permission(CertificateAuthorityArn=ca, Principal="acm.amazonaws.com")
    assert pca.list_permissions(CertificateAuthorityArn=ca)["Permissions"] == []

    activate_pem = activate(pca, ca, "RootCACertificate/V1")
    assert pca.get_certificate_authority_certificate(CertificateAuthorityArn=ca)["Certificate"] == activate_pem
    with pytest.raises(ClientError) as e:
        pca.delete_certificate_authority(CertificateAuthorityArn=ca)
    assert code(e) == "InvalidStateException"
    pca.update_certificate_authority(CertificateAuthorityArn=ca, Status="DISABLED")
    pca.delete_certificate_authority(CertificateAuthorityArn=ca, PermanentDeletionTimeInDays=7)
    described = pca.describe_certificate_authority(CertificateAuthorityArn=ca)["CertificateAuthority"]
    assert described["Status"] == "DELETED" and described["RestorableUntil"]
    pca.restore_certificate_authority(CertificateAuthorityArn=ca)
    assert pca.describe_certificate_authority(CertificateAuthorityArn=ca)[
        "CertificateAuthority"]["Status"] == "DISABLED"
    with pytest.raises(ClientError) as e:
        pca.create_certificate_authority(
            CertificateAuthorityType="ROOT",
            CertificateAuthorityConfiguration={"KeyAlgorithm": "EC_prime256v1",
                                               "SigningAlgorithm": "SHA256WITHECDSA",
                                               "Subject": {"CommonName": "x"}},
            RevocationConfiguration={"CrlConfiguration": {"Enabled": True, "S3BucketName": "bkt"}})
    assert code(e) == "InvalidArgsException"
