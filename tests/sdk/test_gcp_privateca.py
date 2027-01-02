# verifies(L2): gcp/privateca: projects.locations.caPools.create, projects.locations.caPools.get, projects.locations.caPools.list, projects.locations.caPools.patch, projects.locations.caPools.delete, projects.locations.caPools.fetchCaCerts
# verifies(L2): gcp/privateca: projects.locations.caPools.getIamPolicy, projects.locations.caPools.setIamPolicy, projects.locations.caPools.testIamPermissions
# verifies(L2): gcp/privateca: projects.locations.caPools.certificateAuthorities.create, projects.locations.caPools.certificateAuthorities.get, projects.locations.caPools.certificateAuthorities.list, projects.locations.caPools.certificateAuthorities.patch, projects.locations.caPools.certificateAuthorities.delete, projects.locations.caPools.certificateAuthorities.undelete
# verifies(L2): gcp/privateca: projects.locations.caPools.certificateAuthorities.enable, projects.locations.caPools.certificateAuthorities.disable, projects.locations.caPools.certificateAuthorities.fetch, projects.locations.caPools.certificateAuthorities.activate
# verifies(L2): gcp/privateca: projects.locations.caPools.certificates.create, projects.locations.caPools.certificates.get, projects.locations.caPools.certificates.list, projects.locations.caPools.certificates.patch, projects.locations.caPools.certificates.revoke
# verifies(L2): gcp/privateca: projects.locations.certificateTemplates.create, projects.locations.certificateTemplates.get, projects.locations.certificateTemplates.list, projects.locations.certificateTemplates.patch, projects.locations.certificateTemplates.delete
# verifies(L2): gcp/privateca: projects.locations.certificateTemplates.getIamPolicy, projects.locations.certificateTemplates.setIamPolicy, projects.locations.certificateTemplates.testIamPermissions
# verifies(L2): gcp/privateca: projects.locations.caPools.certificateAuthorities.certificateRevocationLists.get, projects.locations.caPools.certificateAuthorities.certificateRevocationLists.list
# verifies(L2): gcp/privateca: projects.locations.operations.get, projects.locations.operations.list, projects.locations.operations.cancel, projects.locations.operations.delete
"""Certificate Authority Service through Google's discovery client, checking what it signs."""
import base64
import datetime
import json
import pathlib
import uuid

import httplib2
import pytest
from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, padding, rsa
from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

import requests

from conftest import start

SPEC = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api" / "privateca.v1.json"
DAY = 86400


@pytest.fixture
def ca(mcle):
    doc = SPEC.read_text()
    options = {"api_endpoint": f"{mcle}/_gcp/privateca/"}
    return build_from_document(doc, http=httplib2.Http(), client_options=options).projects().locations()


@pytest.fixture
def parent():
    return f"projects/ca{uuid.uuid4().hex[:8]}/locations/us-central1"


def refused(call, status, text=""):
    with pytest.raises(HttpError) as e:
        call.execute()
    body = json.loads(e.value.content)["error"]
    assert (e.value.resp.status, text in body["message"]) == (status, True), body


def load(pem):
    return x509.load_pem_x509_certificate(pem.encode())


def verify(cert, issuer):
    key = issuer.public_key()
    if isinstance(key, rsa.RSAPublicKey):
        key.verify(cert.signature, cert.tbs_certificate_bytes, padding.PKCS1v15(), cert.signature_hash_algorithm)
    else:
        key.verify(cert.signature, cert.tbs_certificate_bytes, ec.ECDSA(cert.signature_hash_algorithm))


def public_pem(key):
    return key.public_key().public_bytes(serialization.Encoding.PEM,
                                         serialization.PublicFormat.SubjectPublicKeyInfo)


def authority(kind="SELF_SIGNED", name="Root", algorithm="EC_P256_SHA256", **x509_config):
    return {
        "type": kind,
        "lifetime": f"{365 * DAY}s",
        "keySpec": {"algorithm": algorithm},
        "config": {
            "subjectConfig": {"subject": {"commonName": name, "organization": "Test"}},
            "x509Config": {"caOptions": {"isCa": True, **x509_config},
                           "keyUsage": {"baseKeyUsage": {"certSign": True, "crlSign": True}}},
        },
    }


def leaf(key, name="web.example.com", **x509_config):
    return {
        "lifetime": f"{30 * DAY}s",
        "config": {
            "publicKey": {"format": "PEM", "key": base64.b64encode(public_pem(key)).decode()},
            "subjectConfig": {"subject": {"commonName": name}, "subjectAltName": {"dnsNames": [name]}},
            "x509Config": x509_config or {"keyUsage": {"baseKeyUsage": {"digitalSignature": True},
                                                       "extendedKeyUsage": {"serverAuth": True}}},
        },
    }


def pool(ca, parent, name="pool", tier="ENTERPRISE", **body):
    op = ca.caPools().create(parent=parent, caPoolId=name, body={"tier": tier, **body}).execute()
    assert op["done"] and op["response"]["name"] == f"{parent}/caPools/{name}"
    return op["response"]["name"]


def enabled_root(ca, pool_name, name="root", **spec):
    cas = ca.caPools().certificateAuthorities()
    made = cas.create(parent=pool_name, certificateAuthorityId=name, body=authority(**spec)).execute()["response"]
    assert made["state"] == "STAGED"
    return cas.enable(name=made["name"], body={}).execute()["response"]


def test_a_root_signs_certificates_that_verify_and_revokes_them(ca, parent):
    p = pool(ca, parent)
    root = enabled_root(ca, p, algorithm="RSA_PKCS1_2048_SHA256")
    root_cert = load(root["pemCaCertificates"][0])
    verify(root_cert, root_cert)
    assert root_cert.extensions.get_extension_for_class(x509.BasicConstraints).value.ca

    certificates = ca.caPools().certificates()
    refused(certificates.create(parent=p, body=leaf(ec.generate_private_key(ec.SECP256R1()))), 400, "certificateId")
    key = ec.generate_private_key(ec.SECP256R1())
    made = certificates.create(parent=p, certificateId="web", body=leaf(key)).execute()
    cert = load(made["pemCertificate"])
    verify(cert, root_cert)
    assert cert.public_key().public_numbers() == key.public_key().public_numbers()
    assert cert.subject.get_attributes_for_oid(NameOID.COMMON_NAME)[0].value == "web.example.com"
    assert cert.extensions.get_extension_for_class(x509.SubjectAlternativeName).value.get_values_for_type(
        x509.DNSName) == ["web.example.com"]
    assert list(cert.extensions.get_extension_for_class(x509.ExtendedKeyUsage).value) == [ExtendedKeyUsageOID.SERVER_AUTH]
    assert (cert.extensions.get_extension_for_class(x509.AuthorityKeyIdentifier).value.key_identifier
            == root_cert.extensions.get_extension_for_class(x509.SubjectKeyIdentifier).value.digest)
    assert made["issuerCertificateAuthority"] == root["name"]
    assert made["pemCertificateChain"] == root["pemCaCertificates"]
    serial = int(made["certificateDescription"]["subjectDescription"]["hexSerialNumber"], 16)
    assert serial == cert.serial_number
    assert made["certificateDescription"]["certFingerprint"]["sha256Hash"] == cert.fingerprint(hashes.SHA256()).hex()
    refused(certificates.create(parent=p, certificateId="web", body=leaf(key)), 409)

    assert certificates.get(name=made["name"]).execute()["pemCertificate"] == made["pemCertificate"]
    labelled = certificates.patch(name=made["name"], updateMask="labels", body={"labels": {"a": "b"}}).execute()
    assert labelled["labels"] == {"a": "b"}
    refused(certificates.patch(name=made["name"], updateMask="lifetime", body={"lifetime": "1s"}), 400, "lifetime")
    assert [c["name"] for c in certificates.list(parent=p).execute()["certificates"]] == [made["name"]]

    revoked = certificates.revoke(name=made["name"], body={"reason": "KEY_COMPROMISE"}).execute()
    assert revoked["revocationDetails"]["revocationState"] == "KEY_COMPROMISE"
    refused(certificates.revoke(name=made["name"], body={}), 400, "already revoked")
    lists = ca.caPools().certificateAuthorities().certificateRevocationLists()
    [listed] = lists.list(parent=root["name"]).execute()["certificateRevocationLists"]
    crl = lists.get(name=listed["name"]).execute()
    parsed = x509.load_pem_x509_crl(crl["pemCrl"].encode())
    assert parsed.is_signature_valid(root_cert.public_key())
    assert [r.serial_number for r in parsed] == [cert.serial_number]
    assert parsed.get_revoked_certificate_by_serial_number(serial).extensions.get_extension_for_class(
        x509.CRLReason).value.reason == x509.ReasonFlags.key_compromise
    assert crl["revokedCertificates"][0]["certificate"] == made["name"]
    assert crl["sequenceNumber"] == "1"


def test_signing_requests_and_the_pool_policy(ca, parent):
    policy = {
        "maximumLifetime": f"{DAY}s",
        "allowedKeyTypes": [{"ellipticCurve": {"signatureAlgorithm": "ECDSA_P256"}}],
        "allowedIssuanceModes": {"allowCsrBasedIssuance": True, "allowConfigBasedIssuance": False},
        "baselineValues": {"keyUsage": {"extendedKeyUsage": {"clientAuth": True}}, "caOptions": {"isCa": False}},
    }
    p = pool(ca, parent, issuancePolicy=policy)
    certificates = ca.caPools().certificates()
    key = ec.generate_private_key(ec.SECP256R1())
    csr = (x509.CertificateSigningRequestBuilder()
           .subject_name(x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "client")]))
           .add_extension(x509.SubjectAlternativeName([x509.RFC822Name("a@example.com")]), critical=False)
           .sign(key, hashes.SHA256()).public_bytes(serialization.Encoding.PEM).decode())
    body = {"pemCsr": csr, "lifetime": f"{30 * DAY}s"}
    refused(certificates.create(parent=p, certificateId="c", body=body), 400, "no enabled certificate authority")
    root = enabled_root(ca, p)
    made = certificates.create(parent=p, certificateId="c", body=body).execute()
    cert = load(made["pemCertificate"])
    verify(cert, load(root["pemCaCertificates"][0]))
    assert cert.not_valid_after_utc - cert.not_valid_before_utc == datetime.timedelta(days=1)
    assert list(cert.extensions.get_extension_for_class(x509.ExtendedKeyUsage).value) == [ExtendedKeyUsageOID.CLIENT_AUTH]
    assert not cert.extensions.get_extension_for_class(x509.BasicConstraints).value.ca

    refused(certificates.create(parent=p, certificateId="d", body=leaf(key)), 400, "kind of request")
    wrong = rsa.generate_private_key(65537, 2048)
    csr = (x509.CertificateSigningRequestBuilder()
           .subject_name(x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "client")]))
           .sign(wrong, hashes.SHA256()).public_bytes(serialization.Encoding.PEM).decode())
    refused(certificates.create(parent=p, certificateId="e", body={"pemCsr": csr, "lifetime": "60s"}), 400, "key type")
    dry = certificates.create(parent=p, certificateId="f", validateOnly=True, body=body).execute()
    assert dry["pemCertificate"]
    refused(certificates.get(name=f"{p}/certificates/f"), 404)


def test_templates_limit_and_add_to_a_request(ca, parent):
    p = pool(ca, parent)
    enabled_root(ca, p)
    templates = ca.certificateTemplates()
    body = {
        "predefinedValues": {"keyUsage": {"extendedKeyUsage": {"codeSigning": True}}},
        "identityConstraints": {"allowSubjectPassthrough": False, "allowSubjectAltNamesPassthrough": True},
        "passthroughExtensions": {"knownExtensions": ["BASE_KEY_USAGE"]},
    }
    op = templates.create(parent=parent, certificateTemplateId="signing", body=body).execute()
    name = op["response"]["name"]
    assert templates.get(name=name).execute()["predefinedValues"] == body["predefinedValues"]
    templates.patch(name=name, updateMask="description", body={"description": "d"}).execute()
    assert [t["description"] for t in templates.list(parent=parent).execute()["certificateTemplates"]] == ["d"]
    refused(templates.create(parent=parent, certificateTemplateId="cel",
                             body={"identityConstraints": {"celExpression": {"expression": "true"}}}),
            400, "celExpression")

    request = leaf(ec.generate_private_key(ec.SECP256R1()), name="tool.example.com")
    request["certificateTemplate"] = name
    made = ca.caPools().certificates().create(parent=p, certificateId="t", body=request).execute()
    cert = load(made["pemCertificate"])
    assert not cert.subject.get_attributes_for_oid(NameOID.COMMON_NAME)
    # serverAuth was asked for, but the template passes only base key usage through.
    assert list(cert.extensions.get_extension_for_class(x509.ExtendedKeyUsage).value) == [ExtendedKeyUsageOID.CODE_SIGNING]
    assert cert.extensions.get_extension_for_class(x509.KeyUsage).value.digital_signature

    policy = {"version": 1, "bindings": [{"role": "roles/privateca.templateUser", "members": ["user:a@example.com"]}]}
    templates.testIamPermissions(resource=name, body={"permissions": ["privateca.certificateTemplates.get"]}).execute()
    templates.setIamPolicy(resource=name, body={"policy": policy}).execute()
    assert templates.getIamPolicy(resource=name).execute()["bindings"] == policy["bindings"]
    assert templates.delete(name=name).execute()["done"]
    refused(templates.get(name=name), 404)


def test_a_subordinate_is_activated_by_its_issuer_or_from_outside(ca, parent):
    roots = pool(ca, parent, "roots")
    root = enabled_root(ca, roots)
    subs = pool(ca, parent, "subs")
    cas = ca.caPools().certificateAuthorities()
    made = cas.create(parent=subs, certificateAuthorityId="sub",
                      body=authority("SUBORDINATE", "Sub", maxIssuerPathLength=0)).execute()["response"]
    assert made["state"] == "AWAITING_USER_ACTIVATION"
    refused(cas.enable(name=made["name"], body={}), 400, "state")
    csr = x509.load_pem_x509_csr(cas.fetch(name=made["name"]).execute()["pemCsr"].encode())
    assert csr.is_signature_valid
    issued = ca.caPools().certificates().create(parent=roots, certificateId="sub", body={
        "lifetime": f"{200 * DAY}s",
        "config": {**authority("SUBORDINATE", "Sub", maxIssuerPathLength=0)["config"],
                   "publicKey": {"format": "PEM", "key": base64.b64encode(csr.public_key().public_bytes(
                       serialization.Encoding.PEM, serialization.PublicFormat.SubjectPublicKeyInfo)).decode()}},
    }).execute()
    refused(cas.activate(name=made["name"], body={
        "pemCaCertificate": root["pemCaCertificates"][0],
        "subordinateConfig": {"certificateAuthority": root["name"]}}), 400, "key")
    active = cas.activate(name=made["name"], body={
        "pemCaCertificate": issued["pemCertificate"],
        "subordinateConfig": {"certificateAuthority": root["name"]}}).execute()["response"]
    assert active["state"] == "STAGED" and len(active["pemCaCertificates"]) == 2
    cas.enable(name=made["name"], body={}).execute()
    end = ca.caPools().certificates().create(parent=subs, certificateId="x",
                                             body=leaf(ec.generate_private_key(ec.SECP256R1()))).execute()
    chain = [load(c) for c in [end["pemCertificate"], *end["pemCertificateChain"]]]
    for cert, issuer in zip(chain, chain[1:]):
        verify(cert, issuer)
    deeper = leaf(ec.generate_private_key(ec.SECP256R1()), caOptions={"isCa": True})
    refused(ca.caPools().certificates().create(parent=subs, certificateId="y", body=deeper), 400, "path length")

    # An issuer outside the service, which derives its key identifier its own way.
    outside = cas.create(parent=subs, certificateAuthorityId="ext",
                         body=authority("SUBORDINATE", "External")).execute()["response"]
    csr = x509.load_pem_x509_csr(cas.fetch(name=outside["name"]).execute()["pemCsr"].encode())
    key = ec.generate_private_key(ec.SECP256R1())
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "Corporate")])
    now = datetime.datetime.now(datetime.timezone.utc)

    def build(subject, public, ski):
        return (x509.CertificateBuilder().subject_name(subject).issuer_name(name).public_key(public)
                .serial_number(x509.random_serial_number()).not_valid_before(now - datetime.timedelta(days=1))
                .not_valid_after(now + datetime.timedelta(days=100))
                .add_extension(x509.BasicConstraints(ca=True, path_length=None), critical=True)
                .add_extension(x509.SubjectKeyIdentifier(ski), critical=False)
                .sign(key, hashes.SHA256()).public_bytes(serialization.Encoding.PEM).decode())

    top = build(name, key.public_key(), b"top" * 6)
    signed = build(csr.subject, csr.public_key(), b"mine" * 5)
    cas.activate(name=outside["name"], body={"pemCaCertificate": signed, "subordinateConfig": {
        "pemIssuerChain": {"pemCertificates": [top]}}}).execute()
    cas.enable(name=outside["name"], body={}).execute()
    end = ca.caPools().certificates().create(
        parent=subs, certificateId="z", issuingCertificateAuthorityId="ext",
        body=leaf(ec.generate_private_key(ec.SECP256R1()))).execute()
    aki = load(end["pemCertificate"]).extensions.get_extension_for_class(x509.AuthorityKeyIdentifier).value
    assert aki.key_identifier == b"mine" * 5
    fetched = ca.caPools().fetchCaCerts(caPool=subs, body={}).execute()["caCerts"]
    assert sorted(len(c["certificates"]) for c in fetched) == [2, 2]


def test_authority_states_deletion_and_operations(ca, parent):
    p = pool(ca, parent)
    root = enabled_root(ca, p)
    cas = ca.caPools().certificateAuthorities()
    ca.caPools().certificates().create(parent=p, certificateId="live",
                                       body=leaf(ec.generate_private_key(ec.SECP256R1()))).execute()
    refused(cas.delete(name=root["name"]), 400, "disable")
    assert cas.disable(name=root["name"], body={}).execute()["response"]["state"] == "DISABLED"
    refused(cas.delete(name=root["name"]), 400, "ignoreActiveCertificates")
    gone = cas.delete(name=root["name"], ignoreActiveCertificates=True).execute()["response"]
    assert gone["state"] == "DELETED" and gone["expireTime"] > gone["deleteTime"]
    refused(ca.caPools().delete(name=p), 400, "certificate authorities")
    assert cas.undelete(name=root["name"], body={}).execute()["response"]["state"] == "DISABLED"
    patched = cas.patch(name=root["name"], updateMask="labels", body={"labels": {"k": "v"}}).execute()
    assert patched["response"]["labels"] == {"k": "v"}
    assert [a["name"] for a in cas.list(parent=p).execute()["certificateAuthorities"]] == [root["name"]]
    assert cas.get(name=root["name"]).execute()["state"] == "DISABLED"

    operations = ca.operations()
    listed = operations.list(name=parent).execute()["operations"]
    name = listed[0]["name"]
    assert operations.get(name=name).execute()["done"]
    operations.cancel(name=name, body={}).execute()
    operations.delete(name=name).execute()
    refused(operations.get(name=name), 404)

    cas.delete(name=root["name"], ignoreActiveCertificates=True, skipGracePeriod=True).execute()
    refused(cas.get(name=root["name"]), 404)
    assert ca.caPools().delete(name=p).execute()["done"]
    refused(ca.caPools().get(name=p), 404)


def test_pools_their_policies_and_devops_tier(ca, parent):
    pools = ca.caPools()
    refused(pools.create(parent=parent, caPoolId="x", body={}), 400, "tier")
    refused(pools.create(parent=parent, caPoolId="x",
                         body={"tier": "DEVOPS", "publishingOptions": {"publishCrl": True}}), 400, "publish")
    p = pool(ca, parent, "ops", "DEVOPS")
    refused(pools.patch(name=p, updateMask="tier", body={"tier": "ENTERPRISE"}), 400, "tier")
    pools.patch(name=p, updateMask="labels", body={"labels": {"env": "dev"}}).execute()
    assert pools.get(name=p).execute()["labels"] == {"env": "dev"}
    assert [x["name"] for x in pools.list(parent=parent).execute()["caPools"]] == [p]
    policy = {"bindings": [{"role": "roles/privateca.certificateRequester", "members": ["user:a@example.com"]}]}
    pools.testIamPermissions(resource=p, body={"permissions": ["privateca.caPools.get"]}).execute()
    pools.setIamPolicy(resource=p, body={"policy": policy}).execute()
    assert pools.getIamPolicy(resource=p).execute()["bindings"] == policy["bindings"]
    enabled_root(ca, p)
    made = pools.certificates().create(parent=p, body=leaf(ec.generate_private_key(ec.SECP256R1()))).execute()
    assert made["pemCertificate"] and "name" not in made
    refused(pools.certificates().list(parent=p), 400, "DevOps")


@pytest.fixture(scope="module")
def enforced():
    yield from start({"MCLE_IAM": "enforce"})


def test_roles_decide_who_may_issue(enforced, parent):
    project = parent.split("/")[1]
    part = lambda v: base64.urlsafe_b64encode(json.dumps(v).encode()).decode().rstrip("=")

    def bearer(who):
        email = f"{who}@{project}.iam.gserviceaccount.com"
        return email, {"authorization": f"Bearer {part({'alg': 'RS256'})}.{part({'email': email})}.c2ln"}

    auditor, headers = bearer("auditor")
    requests.post(f"{enforced}/v1/projects/{project}:setIamPolicy", timeout=30, json={"policy": {"bindings": [
        {"role": "roles/privateca.auditor", "members": [f"serviceAccount:{auditor}"]}]}}).raise_for_status()
    service = build_from_document(SPEC.read_text(), http=httplib2.Http(),
                                  client_options={"api_endpoint": f"{enforced}/_gcp/privateca/"})
    pools = service.projects().locations().caPools()

    def call(who, request):
        request.headers.update(who)
        return request

    call(headers, pools.list(parent=parent)).execute()
    refused(call(headers, pools.create(parent=parent, caPoolId="p", body={"tier": "DEVOPS"})), 403)
    refused(call(bearer("stranger")[1], pools.list(parent=parent)), 403)


def download(url):
    got = requests.get(url, timeout=30)
    assert got.status_code == 200, (url, got.text)
    return got.content


@pytest.mark.parametrize("encoding", ["PEM", "DER"])
def test_publication_to_cloud_storage(ca, parent, encoding):
    parse_cert = x509.load_pem_x509_certificate if encoding == "PEM" else x509.load_der_x509_certificate
    parse_list = x509.load_pem_x509_crl if encoding == "PEM" else x509.load_der_x509_crl
    options = {"publishCaCert": True, "publishCrl": True, "encodingFormat": encoding}
    p = pool(ca, parent, publishingOptions=options)
    root = enabled_root(ca, p)
    urls = root["accessUrls"]
    published = parse_cert(download(urls["caCertificateAccessUrl"]))
    assert published == load(root["pemCaCertificates"][0])
    [list_url] = urls["crlAccessUrls"]
    first = parse_list(download(list_url))
    assert len(first) == 0 and first.is_signature_valid(published.public_key())

    certificates = ca.caPools().certificates()
    made = certificates.create(parent=p, certificateId="web",
                               body=leaf(ec.generate_private_key(ec.SECP256R1()))).execute()
    cert = load(made["pemCertificate"])
    access = cert.extensions.get_extension_for_class(x509.AuthorityInformationAccess).value
    assert [a.access_location.value for a in access] == [urls["caCertificateAccessUrl"]]
    points = cert.extensions.get_extension_for_class(x509.CRLDistributionPoints).value
    assert [n.value for point in points for n in point.full_name] == [list_url]

    certificates.revoke(name=made["name"], body={"reason": "KEY_COMPROMISE"}).execute()
    second = parse_list(download(list_url))
    assert second.get_revoked_certificate_by_serial_number(cert.serial_number) is not None
    assert second.is_signature_valid(published.public_key())


def test_publication_to_a_named_bucket_and_after_a_patch(mcle, ca, parent):
    project = parent.split("/")[1]
    bucket = f"{project}-ca"
    cas = ca.caPools().certificateAuthorities()
    p = pool(ca, parent)
    body = {**authority(), "gcsBucket": bucket}
    refused(cas.create(parent=p, certificateAuthorityId="early", body=body), 400, "cannot be used")
    made = requests.post(f"{mcle}/_gcp/storage/storage/v1/b?project={project}", json={"name": bucket}, timeout=30)
    assert made.status_code == 200, made.text
    op = cas.create(parent=p, certificateAuthorityId="root", body=body).execute()
    assert op["response"]["accessUrls"] == {}

    ca.caPools().patch(name=p, updateMask="publishingOptions",
                       body={"publishingOptions": {"publishCaCert": True}}).execute()
    urls = cas.get(name=f"{p}/certificateAuthorities/root").execute()["accessUrls"]
    assert list(urls) == ["caCertificateAccessUrl"] and f"/b/{bucket}/o/" in urls["caCertificateAccessUrl"]
    assert download(urls["caCertificateAccessUrl"]).startswith(b"-----BEGIN CERTIFICATE-----")

    refused(ca.caPools().create(parent=parent, caPoolId="devops",
                                body={"tier": "DEVOPS", "publishingOptions": {"publishCrl": True}}),
            400, "DevOps")
