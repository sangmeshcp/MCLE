# verifies(L2): aws/acm: RequestCertificate, DescribeCertificate, ListCertificates, DeleteCertificate
# verifies(L2): aws/acm: ImportCertificate, GetCertificate
# verifies(L2): aws/acm: ListTagsForCertificate, AddTagsToCertificate, RemoveTagsFromCertificate, UpdateCertificateOptions
import datetime

import boto3
import pytest
from botocore.exceptions import ClientError
from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import rsa
from cryptography.x509.oid import NameOID


@pytest.fixture
def acm(sandbox):
    url, sb = sandbox
    return boto3.client("acm", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def self_signed(cn):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, cn)])
    now = datetime.datetime.now(datetime.timezone.utc)
    cert = (x509.CertificateBuilder().subject_name(name).issuer_name(name).public_key(key.public_key())
            .serial_number(x509.random_serial_number()).not_valid_before(now)
            .not_valid_after(now + datetime.timedelta(days=30)).sign(key, hashes.SHA256()))
    return (cert.public_bytes(serialization.Encoding.PEM),
            key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                              serialization.NoEncryption()))


def test_request_describe_list_delete(acm):
    arn = acm.request_certificate(DomainName="app.example.com", SubjectAlternativeNames=["api.example.com"],
                                  ValidationMethod="DNS")["CertificateArn"]
    assert arn.startswith("arn:aws:acm:us-east-1:") and "certificate/" in arn
    c = acm.describe_certificate(CertificateArn=arn)["Certificate"]
    assert c["DomainName"] == "app.example.com" and c["Status"] == "ISSUED" and c["Type"] == "AMAZON_ISSUED"
    assert c["SubjectAlternativeNames"] == ["app.example.com", "api.example.com"]
    dvo = {d["DomainName"]: d for d in c["DomainValidationOptions"]}
    assert set(dvo) == {"app.example.com", "api.example.com"}
    assert all(d["ValidationStatus"] == "SUCCESS" and d["ResourceRecord"]["Type"] == "CNAME" for d in dvo.values())

    other = acm.request_certificate(DomainName="other.example.com", ValidationMethod="EMAIL")["CertificateArn"]
    assert acm.describe_certificate(CertificateArn=other)["Certificate"]["DomainValidationOptions"][0]["ValidationEmails"]
    listed = acm.list_certificates()["CertificateSummaryList"]
    assert {x["CertificateArn"] for x in listed} == {arn, other}
    assert {x["DomainName"] for x in listed} == {"app.example.com", "other.example.com"}

    acm.delete_certificate(CertificateArn=other)
    assert code(acm.describe_certificate, CertificateArn=other) == "ResourceNotFoundException"
    assert code(acm.delete_certificate, CertificateArn=other) == "ResourceNotFoundException"
    assert [x["CertificateArn"] for x in acm.list_certificates()["CertificateSummaryList"]] == [arn]


def test_import_and_get(acm):
    pem, key = self_signed("imported.example.com")
    arn = acm.import_certificate(Certificate=pem, PrivateKey=key)["CertificateArn"]
    c = acm.describe_certificate(CertificateArn=arn)["Certificate"]
    assert c["Type"] == "IMPORTED" and c["Status"] == "ISSUED"
    got = acm.get_certificate(CertificateArn=arn)
    assert got["Certificate"].strip() == pem.decode().strip()
    assert code(acm.get_certificate, CertificateArn=arn + "-missing") == "ResourceNotFoundException"


def test_tags_and_options(acm):
    arn = acm.request_certificate(DomainName="t.example.com", Tags=[{"Key": "env", "Value": "dev"}])["CertificateArn"]
    assert acm.list_tags_for_certificate(CertificateArn=arn)["Tags"] == [{"Key": "env", "Value": "dev"}]
    acm.add_tags_to_certificate(CertificateArn=arn, Tags=[{"Key": "team", "Value": "a"}])
    tags = {t["Key"]: t["Value"] for t in acm.list_tags_for_certificate(CertificateArn=arn)["Tags"]}
    assert tags == {"env": "dev", "team": "a"}
    acm.remove_tags_from_certificate(CertificateArn=arn, Tags=[{"Key": "env", "Value": "dev"}])
    assert acm.list_tags_for_certificate(CertificateArn=arn)["Tags"] == [{"Key": "team", "Value": "a"}]

    acm.update_certificate_options(CertificateArn=arn, Options={"CertificateTransparencyLoggingPreference": "DISABLED"})
    opts = acm.describe_certificate(CertificateArn=arn)["Certificate"]["Options"]
    assert opts["CertificateTransparencyLoggingPreference"] == "DISABLED"
    assert code(acm.update_certificate_options, CertificateArn=arn + "-missing",
                Options={"CertificateTransparencyLoggingPreference": "ENABLED"}) == "ResourceNotFoundException"
    assert code(acm.list_tags_for_certificate, CertificateArn=arn + "-missing") == "ResourceNotFoundException"
