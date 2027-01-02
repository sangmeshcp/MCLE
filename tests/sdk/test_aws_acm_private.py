# verifies(L2): aws/acm: RequestCertificate, DescribeCertificate, GetCertificate, ExportCertificate
"""ACM certificates issued by a Private CA of the same emulator."""
import pytest
from botocore.exceptions import ClientError
from cryptography import x509
from cryptography.hazmat.primitives import serialization

from test_aws_acm_pca import activate, authority, code
from test_aws_iam_resources import client


def active_root(pca):
    ca = authority(pca, "ROOT", "private-root")
    return ca, activate(pca, ca, "RootCACertificate/V1")


def names(cert):
    return cert.extensions.get_extension_for_class(x509.SubjectAlternativeName).value.get_values_for_type(x509.DNSName)


@pytest.mark.parametrize("algorithm", ["RSA_2048", "EC_prime256v1"])
def test_a_private_certificate_is_issued_by_the_authority(mcle, algorithm):
    pca, acm = client(mcle, "acm-pca"), client(mcle, "acm")
    ca, root = active_root(pca)
    arn = acm.request_certificate(
        DomainName="svc.internal.example", SubjectAlternativeNames=["alt.internal.example"],
        CertificateAuthorityArn=ca, KeyAlgorithm=algorithm)["CertificateArn"]

    described = acm.describe_certificate(CertificateArn=arn)["Certificate"]
    assert (described["Type"], described["Status"]) == ("PRIVATE", "ISSUED")
    assert described["CertificateAuthorityArn"] == ca
    assert described["KeyAlgorithm"].replace("-", "_") == algorithm
    assert described["Issuer"] == "Example"
    assert not described.get("DomainValidationOptions")

    got = acm.get_certificate(CertificateArn=arn)
    leaf = x509.load_pem_x509_certificate(got["Certificate"].encode())
    parent = x509.load_pem_x509_certificate(root.encode())
    leaf.verify_directly_issued_by(parent)
    assert got["CertificateChain"].strip() == root.strip()
    assert names(leaf) == ["svc.internal.example", "alt.internal.example"]
    assert described["Serial"].replace(":", "") == format(leaf.serial_number, "032x")

    exported = acm.export_certificate(CertificateArn=arn, Passphrase=b"correct horse")
    assert exported["PrivateKey"].startswith("-----BEGIN ENCRYPTED PRIVATE KEY-----")
    key = serialization.load_pem_private_key(exported["PrivateKey"].encode(), b"correct horse")
    assert key.public_key().public_numbers() == leaf.public_key().public_numbers()
    assert exported["Certificate"] == got["Certificate"]
    with pytest.raises(ValueError):
        serialization.load_pem_private_key(exported["PrivateKey"].encode(), b"wrong horse")


def test_private_requests_that_cannot_be_met(mcle):
    pca, acm = client(mcle, "acm-pca"), client(mcle, "acm")
    pending = authority(pca, "ROOT", "never-activated")
    missing = pending.rsplit("/", 1)[0] + "/00000000-0000-0000-0000-000000000000"

    for ca, reason in [(pending, "PCA_INVALID_STATE"), (missing, "PCA_RESOURCE_NOT_FOUND")]:
        arn = acm.request_certificate(DomainName="a.example", CertificateAuthorityArn=ca)["CertificateArn"]
        described = acm.describe_certificate(CertificateArn=arn)["Certificate"]
        assert (described["Status"], described["FailureReason"]) == ("FAILED", reason)
        assert described["Type"] == "PRIVATE"

    with pytest.raises(ClientError) as e:
        acm.request_certificate(DomainName="a.example", CertificateAuthorityArn="arn:aws:iam::000000000000:role/x")
    assert code(e) in ("InvalidArnException", "ValidationException")

    public = acm.request_certificate(DomainName="b.example")["CertificateArn"]
    with pytest.raises(ClientError) as e:
        acm.export_certificate(CertificateArn=public, Passphrase=b"correct horse")
    assert code(e) == "ValidationException"
