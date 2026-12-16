# verifies(L2): oci/identity: GetTenancy, ListRegions, ListRegionSubscriptions, ListAvailabilityDomains, ListFaultDomains
# verifies(L2): oci/identity: CreateTagNamespace, GetTagNamespace, ListTagNamespaces, UpdateTagNamespace, DeleteTagNamespace, CascadeDeleteTagNamespace
# verifies(L2): oci/identity: CreateTag, GetTag, ListTags, UpdateTag, DeleteTag, GetTaggingWorkRequest
import uuid

import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
TENANCY = "ocid1.tenancy.oc1..t"
M = oci.identity.models


@pytest.fixture
def idc(mcle, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    cfg = {"region": "us-ashburn-1", "tenancy": TENANCY, "user": "ocid1.user.oc1..u",
           "fingerprint": FINGERPRINT, "key_file": str(key_file)}
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], FINGERPRINT, str(key_file))
    return oci.identity.IdentityClient(cfg, signer=signer, service_endpoint=mcle)


@pytest.fixture
def comp():
    return "ocid1.compartment.oc1.." + uuid.uuid4().hex[:12]


def test_tenancy_and_regions(idc):
    t = idc.get_tenancy(TENANCY).data
    assert t.id == TENANCY and t.home_region_key
    with pytest.raises(oci.exceptions.ServiceError) as e:
        idc.get_tenancy("ocid1.tenancy.oc1..other")
    assert e.value.status == 404

    regions = idc.list_regions().data
    assert "us-ashburn-1" in [r.name for r in regions] and all(r.key for r in regions)
    subs = idc.list_region_subscriptions(TENANCY).data
    assert [(s.region_name, s.is_home_region, s.status) for s in subs] == [("us-ashburn-1", True, "READY")]

    ads = idc.list_availability_domains(TENANCY).data
    assert ads and all(a.name and a.compartment_id == TENANCY for a in ads)
    fds = idc.list_fault_domains(TENANCY, ads[0].name).data
    assert [f.name for f in fds] == ["FAULT-DOMAIN-1", "FAULT-DOMAIN-2", "FAULT-DOMAIN-3"]
    assert all(f.availability_domain == ads[0].name for f in fds)


def test_tag_namespaces_and_tags(idc, comp):
    ns = idc.create_tag_namespace(M.CreateTagNamespaceDetails(compartment_id=comp, name="ops", description="d")).data
    assert ns.id.startswith("ocid1.tagnamespace.") and ns.lifecycle_state == "ACTIVE" and not ns.is_retired
    with pytest.raises(oci.exceptions.ServiceError) as e:
        idc.create_tag_namespace(M.CreateTagNamespaceDetails(compartment_id=comp, name="ops", description="d"))
    assert e.value.status == 409
    assert idc.get_tag_namespace(ns.id).data.name == "ops"
    assert [n.name for n in idc.list_tag_namespaces(comp).data] == ["ops"]

    tag = idc.create_tag(ns.id, M.CreateTagDetails(name="owner", description="who")).data
    assert tag.tag_namespace_id == ns.id and tag.tag_namespace_name == "ops" and tag.lifecycle_state == "ACTIVE"
    assert idc.get_tag(ns.id, "owner").data.description == "who"
    idc.create_tag(ns.id, M.CreateTagDetails(name="env", description="e"))
    assert sorted(t.name for t in idc.list_tags(ns.id).data) == ["env", "owner"]
    assert idc.update_tag(ns.id, "owner", M.UpdateTagDetails(description="owner team")).data.description == "owner team"

    with pytest.raises(oci.exceptions.ServiceError) as e:
        idc.delete_tag_namespace(ns.id)
    assert e.value.status == 409

    r = idc.delete_tag(ns.id, "env")
    wr = idc.get_tagging_work_request(r.headers["opc-work-request-id"]).data
    assert wr.status == "SUCCEEDED"
    assert idc.get_tag(ns.id, "env").data.lifecycle_state == "DELETED"

    assert idc.update_tag_namespace(ns.id, M.UpdateTagNamespaceDetails(description="new", is_retired=True)).data.is_retired
    assert idc.get_tag(ns.id, "owner").data.is_retired

    r = idc.cascade_delete_tag_namespace(ns.id)
    assert idc.get_tagging_work_request(r.headers["opc-work-request-id"]).data.status == "SUCCEEDED"
    assert idc.get_tag_namespace(ns.id).data.lifecycle_state == "DELETED"
    assert idc.list_tag_namespaces(comp).data == []


def test_delete_empty_tag_namespace(idc, comp):
    ns = idc.create_tag_namespace(M.CreateTagNamespaceDetails(compartment_id=comp, name="empty", description="d")).data
    idc.delete_tag_namespace(ns.id)
    assert idc.list_tag_namespaces(comp).data == []
