# verifies(L2): oci/dns: ListZones, UpdateZone, UpdateZoneRecords, GetRRSet, PatchRRSet
import uuid

import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
M = oci.dns.models


@pytest.fixture
def dns(mcle, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    cfg = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
           "fingerprint": FINGERPRINT, "key_file": str(key_file)}
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], FINGERPRINT, str(key_file))
    return oci.dns.DnsClient(cfg, signer=signer, service_endpoint=mcle)


@pytest.fixture
def comp():
    return "ocid1.compartment.oc1.." + uuid.uuid4().hex[:8]


def rec(domain, rdata, rtype="A", ttl=60):
    return M.RecordDetails(domain=domain, rtype=rtype, rdata=rdata, ttl=ttl)


def test_zones(dns, comp):
    name = f"z{uuid.uuid4().hex[:6]}.test"
    z = dns.create_zone(M.CreateZoneDetails(name=name, zone_type="PRIMARY", compartment_id=comp)).data
    dns.create_zone(M.CreateZoneDetails(name=f"o{name}", zone_type="PRIMARY", compartment_id=comp))
    assert sorted(x.name for x in dns.list_zones(comp).data) == sorted([name, f"o{name}"])
    assert [x.name for x in dns.list_zones(comp, name=name).data] == [name]

    dns.update_zone(name, M.UpdateZoneDetails(freeform_tags={"env": "t"}))
    assert dns.get_zone(name).data.freeform_tags == {"env": "t"}
    assert dns.get_zone(name).data.id == z.id


def test_record_sets(dns, comp):
    name = f"r{uuid.uuid4().hex[:6]}.test"
    dns.create_zone(M.CreateZoneDetails(name=name, zone_type="PRIMARY", compartment_id=comp))
    app = f"app.{name}"

    dns.patch_rr_set(name, app, "A", M.PatchRRSetDetails(items=[
        M.RecordOperation(operation="ADD", domain=app, rtype="A", rdata="10.0.0.1", ttl=60),
        M.RecordOperation(operation="ADD", domain=app, rtype="A", rdata="10.0.0.2", ttl=60)]))
    rr = dns.get_rr_set(name, app, "A").data
    assert sorted(i.rdata for i in rr.items) == ["10.0.0.1", "10.0.0.2"]

    dns.patch_rr_set(name, app, "A", M.PatchRRSetDetails(items=[
        M.RecordOperation(operation="REMOVE", domain=app, rtype="A", rdata="10.0.0.1")]))
    assert [i.rdata for i in dns.get_rr_set(name, app, "A").data.items] == ["10.0.0.2"]

    dns.update_zone_records(name, M.UpdateZoneRecordsDetails(items=[rec(app, "10.9.9.9"), rec(f"web.{name}", "10.8.8.8")]))
    items = dns.get_zone_records(name).data.items
    assert {(i.domain, i.rdata) for i in items if i.rtype == "A"} == {(app, "10.9.9.9"), (f"web.{name}", "10.8.8.8")}
