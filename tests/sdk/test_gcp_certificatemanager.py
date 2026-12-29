# verifies(L2): gcp/certificatemanager: projects.locations.certificates.create, projects.locations.certificates.get, projects.locations.certificates.list, projects.locations.certificates.patch, projects.locations.certificates.delete
# verifies(L2): gcp/certificatemanager: projects.locations.certificateMaps.create, projects.locations.certificateMaps.get, projects.locations.certificateMaps.list, projects.locations.certificateMaps.patch, projects.locations.certificateMaps.delete
# verifies(L2): gcp/certificatemanager: projects.locations.certificateMaps.certificateMapEntries.create, projects.locations.certificateMaps.certificateMapEntries.get, projects.locations.certificateMaps.certificateMapEntries.list, projects.locations.certificateMaps.certificateMapEntries.patch, projects.locations.certificateMaps.certificateMapEntries.delete
# verifies(L2): gcp/certificatemanager: projects.locations.dnsAuthorizations.create, projects.locations.dnsAuthorizations.get, projects.locations.dnsAuthorizations.list, projects.locations.dnsAuthorizations.patch, projects.locations.dnsAuthorizations.delete
# verifies(L2): gcp/certificatemanager: projects.locations.trustConfigs.create, projects.locations.trustConfigs.get, projects.locations.trustConfigs.list, projects.locations.trustConfigs.patch, projects.locations.trustConfigs.delete
# verifies(L2): gcp/certificatemanager: projects.locations.certificateIssuanceConfigs.create, projects.locations.certificateIssuanceConfigs.get, projects.locations.certificateIssuanceConfigs.list, projects.locations.certificateIssuanceConfigs.patch, projects.locations.certificateIssuanceConfigs.delete
# verifies(L2): gcp/certificatemanager: projects.locations.operations.get, projects.locations.operations.list, projects.locations.operations.cancel, projects.locations.operations.delete
"""Certificate Manager through Google's discovery client, with its allow and deny cases."""
import base64
import datetime
import json
import pathlib
import uuid

import httplib2
import pytest
import requests
from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.x509.oid import NameOID
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

from conftest import start

SPECS = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api"


def client(base, name, path=""):
    doc = (SPECS / name).read_text()
    return build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": f"{base}/{path}"})


@pytest.fixture
def cm(mcle):
    return client(mcle, "certificatemanager.v1.json", "_gcp/certificatemanager/").projects().locations()


@pytest.fixture
def project():
    return "cm" + uuid.uuid4().hex[:8]


def pem(*names):
    key = ec.generate_private_key(ec.SECP256R1())
    subject = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, names[0])])
    now = datetime.datetime.now(datetime.timezone.utc)
    cert = (x509.CertificateBuilder().subject_name(subject).issuer_name(subject).public_key(key.public_key())
            .serial_number(1).not_valid_before(now - datetime.timedelta(days=1))
            .not_valid_after(datetime.datetime(2040, 1, 2, tzinfo=datetime.timezone.utc))
            .add_extension(x509.SubjectAlternativeName([x509.DNSName(n) for n in names]), critical=False)
            .sign(key, hashes.SHA256()))
    return (cert.public_bytes(serialization.Encoding.PEM).decode(),
            key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                              serialization.NoEncryption()).decode())


def status(call):
    with pytest.raises(HttpError) as e:
        call.execute()
    return e.value.resp.status, json.loads(e.value.content)["error"]["status"]


def test_self_managed_certificate_and_map(cm, project):
    parent = f"projects/{project}/locations/global"
    certificate, key = pem("a.example.com", "b.example.com")
    certs = cm.certificates()
    body = {"labels": {"env": "dev"}, "selfManaged": {"pemCertificate": certificate, "pemPrivateKey": key}}
    op = certs.create(parent=parent, certificateId="c1", body=body).execute()
    assert op["done"] and op["response"]["name"] == f"{parent}/certificates/c1"
    name = op["response"]["name"]
    got = certs.get(name=name).execute()
    assert got["sanDnsnames"] == ["a.example.com", "b.example.com"]
    assert got["expireTime"].startswith("2040-01-02") and got["pemCertificate"] == certificate
    assert "PRIVATE KEY" not in json.dumps(got)
    assert status(certs.create(parent=parent, certificateId="c1", body=body)) == (409, "ALREADY_EXISTS")
    assert status(certs.create(parent=parent, certificateId="c2", body={"selfManaged": {
        "pemCertificate": "nope", "pemPrivateKey": key}}))[0] == 400
    certs.patch(name=name, updateMask="labels", body={"labels": {"env": "prod"}}).execute()
    assert certs.get(name=name).execute()["labels"] == {"env": "prod"}
    assert status(certs.patch(name=name, updateMask="sanDnsnames", body={}))[0] == 400
    assert [c["name"] for c in certs.list(parent=parent).execute()["certificates"]] == [name]

    maps = cm.certificateMaps()
    map_name = maps.create(parent=parent, certificateMapId="m1", body={}).execute()["response"]["name"]
    maps.patch(name=map_name, updateMask="description", body={"description": "d"}).execute()
    assert maps.get(name=map_name).execute()["description"] == "d"
    assert len(maps.list(parent=parent).execute()["certificateMaps"]) == 1

    entries = maps.certificateMapEntries()
    entry = entries.create(parent=map_name, certificateMapEntryId="e1", body={
        "hostname": "a.example.com", "certificates": [name]}).execute()["response"]
    assert entry["state"] == "ACTIVE"
    assert status(entries.create(parent=map_name, certificateMapEntryId="e2", body={
        "hostname": "x.example.com", "certificates": [f"{parent}/certificates/none"]}))[1] == "FAILED_PRECONDITION"
    entries.patch(name=entry["name"], updateMask="description", body={"description": "e"}).execute()
    assert entries.get(name=entry["name"]).execute()["description"] == "e"
    assert len(entries.list(parent=map_name).execute()["certificateMapEntries"]) == 1

    assert status(certs.delete(name=name))[1] == "FAILED_PRECONDITION"
    assert status(maps.delete(name=map_name))[1] == "FAILED_PRECONDITION"
    entries.delete(name=entry["name"]).execute()
    maps.delete(name=map_name).execute()
    certs.delete(name=name).execute()
    assert status(certs.get(name=name)) == (404, "NOT_FOUND")


def test_managed_certificate_becomes_active_with_its_dns_record(mcle, cm, project):
    parent = f"projects/{project}/locations/global"
    auths = cm.dnsAuthorizations()
    auth = auths.create(parent=parent, dnsAuthorizationId="a1", body={"domain": f"{project}.example.com"}
                        ).execute()["response"]
    record = auth["dnsResourceRecord"]
    assert record["type"] == "CNAME" and record["name"] == f"_acme-challenge.{project}.example.com."
    auths.patch(name=auth["name"], updateMask="description", body={"description": "d"}).execute()
    assert auths.get(name=auth["name"]).execute()["description"] == "d"
    assert len(auths.list(parent=parent).execute()["dnsAuthorizations"]) == 1

    certs = cm.certificates()
    managed = {"managed": {"domains": [f"{project}.example.com", f"*.{project}.example.com"],
                           "dnsAuthorizations": [auth["name"]]}}
    name = certs.create(parent=parent, certificateId="m", body=managed).execute()["response"]["name"]
    assert certs.get(name=name).execute()["managed"]["state"] == "PROVISIONING"
    assert status(certs.create(parent=parent, certificateId="n", body={"managed": {
        "domains": ["other.org"], "dnsAuthorizations": [auth["name"]]}}))[0] == 400

    dns = client(mcle, "dns.v1.json", "_gcp/dns/")
    dns.managedZones().create(project=project, body={"name": "z", "dnsName": f"{project}.example.com."}).execute()
    dns.resourceRecordSets().create(project=project, managedZone="z", body={
        "name": record["name"], "type": "CNAME", "ttl": 60, "rrdatas": [record["data"]]}).execute()
    assert certs.get(name=name).execute()["managed"]["state"] == "ACTIVE"
    assert status(auths.delete(name=auth["name"]))[1] == "FAILED_PRECONDITION"
    certs.delete(name=name).execute()
    auths.delete(name=auth["name"]).execute()


def test_trust_and_issuance_configs_and_operations(cm, project):
    parent = f"projects/{project}/locations/us-central1"
    anchor, _ = pem("ca.example.com")
    trust = cm.trustConfigs()
    op = trust.create(parent=parent, trustConfigId="t", body={
        "trustStores": [{"trustAnchors": [{"pemCertificate": anchor}]}]}).execute()
    got = trust.get(name=op["response"]["name"]).execute()
    assert status(trust.patch(name=got["name"], updateMask="description",
                              body={"description": "x", "etag": "stale"}))[1] in ("ABORTED", "INVALID_ARGUMENT")
    trust.patch(name=got["name"], updateMask="description", body={"description": "x"}).execute()
    assert len(trust.list(parent=parent).execute()["trustConfigs"]) == 1
    assert status(trust.delete(name=got["name"], etag="stale"))[1] == "ABORTED"
    trust.delete(name=got["name"]).execute()

    issuance = cm.certificateIssuanceConfigs()
    config = {"keyAlgorithm": "ECDSA_P256", "lifetime": "2592000s", "rotationWindowPercentage": 50,
              "certificateAuthorityConfig": {"certificateAuthorityServiceConfig": {
                  "caPool": f"projects/{project}/locations/us-central1/caPools/p"}}}
    made = issuance.create(parent=parent, certificateIssuanceConfigId="i", body=config).execute()["response"]
    issuance.patch(name=made["name"], updateMask="labels", body={"labels": {"a": "b"}}).execute()
    assert issuance.get(name=made["name"]).execute()["labels"] == {"a": "b"}
    assert len(issuance.list(parent=parent).execute()["certificateIssuanceConfigs"]) == 1
    issuance.delete(name=made["name"]).execute()

    operations = cm.operations()
    assert operations.get(name=op["name"]).execute()["done"]
    listed = operations.list(name=parent).execute()["operations"]
    assert op["name"] in [o["name"] for o in listed]
    operations.cancel(name=op["name"], body={}).execute()
    operations.delete(name=op["name"]).execute()
    assert status(operations.get(name=op["name"]))[0] == 404


@pytest.fixture(scope="module")
def enforced():
    yield from start({"MCLE_IAM": "enforce"})


def test_allow_and_deny(enforced, project):
    part = lambda v: base64.urlsafe_b64encode(json.dumps(v).encode()).decode().rstrip("=")

    def bearer(who):
        email = f"{who}@{project}.iam.gserviceaccount.com"
        return email, {"authorization": f"Bearer {part({'alg': 'RS256'})}.{part({'email': email})}.c2ln"}

    viewer, headers = bearer("viewer")
    requests.post(f"{enforced}/v1/projects/{project}:setIamPolicy", timeout=30, json={"policy": {"bindings": [
        {"role": "roles/certificatemanager.viewer", "members": [f"serviceAccount:{viewer}"]}]}}).raise_for_status()
    cm = client(enforced, "certificatemanager.v1.json", "_gcp/certificatemanager/").projects().locations()
    parent = f"projects/{project}/locations/global"

    def call(who, request):
        request.headers.update(who)
        return request

    call(headers, cm.certificateMaps().list(parent=parent)).execute()
    create = lambda: cm.certificateMaps().create(parent=parent, certificateMapId="m", body={})
    assert status(call(headers, create()))[0] == 403
    assert status(call(bearer("stranger")[1], cm.certificateMaps().list(parent=parent)))[0] == 403
