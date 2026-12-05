# verifies(L2): oci/identity: CreateCompartment, GetCompartment, ListCompartments, UpdateCompartment, DeleteCompartment
# verifies(L2): oci/identity: CreateUser, GetUser, ListUsers, UpdateUser, DeleteUser, CreateGroup, GetGroup, ListGroups, UpdateGroup, DeleteGroup
# verifies(L2): oci/identity: AddUserToGroup, GetUserGroupMembership, ListUserGroupMemberships, RemoveUserFromGroup
# verifies(L2): oci/identity: CreateDynamicGroup, GetDynamicGroup, ListDynamicGroups, UpdateDynamicGroup, DeleteDynamicGroup
# verifies(L2): oci/identity: CreatePolicy, GetPolicy, ListPolicies, UpdatePolicy, DeletePolicy
import oci
import pytest
import requests
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

from conftest import start

TENANCY = "ocid1.tenancy.oc1..iamtest"
FP = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
M = oci.identity.models


def signer(tmp_path, user):
    key = tmp_path / f"{user[-8:]}.pem"
    key.write_bytes(rsa.generate_private_key(public_exponent=65537, key_size=2048).private_bytes(
        serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL, serialization.NoEncryption()))
    cfg = {"region": "us-ashburn-1", "tenancy": TENANCY, "user": user, "fingerprint": FP, "key_file": str(key)}
    return cfg, oci.signer.Signer(TENANCY, user, FP, str(key))


@pytest.fixture(scope="module")
def mcle_oci():
    yield from start()


def test_identity_resources(mcle_oci, tmp_path):
    cfg, sig = signer(tmp_path, "ocid1.user.oc1..admin")
    idc = oci.identity.IdentityClient(cfg, signer=sig, service_endpoint=mcle_oci)
    comp = idc.create_compartment(M.CreateCompartmentDetails(compartment_id=TENANCY, name="app", description="d")).data
    assert comp.id.startswith("ocid1.compartment.") and comp.lifecycle_state == "ACTIVE"
    assert idc.update_compartment(comp.id, M.UpdateCompartmentDetails(description="d2")).data.description == "d2"
    assert [c.name for c in idc.list_compartments(TENANCY).data] == ["app"]

    user = idc.create_user(M.CreateUserDetails(compartment_id=TENANCY, name="dev", description="d")).data
    group = idc.create_group(M.CreateGroupDetails(compartment_id=TENANCY, name="Devs", description="d")).data
    with pytest.raises(oci.exceptions.ServiceError) as e:
        idc.create_group(M.CreateGroupDetails(compartment_id=TENANCY, name="Devs", description="d"))
    assert e.value.status == 409
    m = idc.add_user_to_group(M.AddUserToGroupDetails(user_id=user.id, group_id=group.id)).data
    assert idc.get_user_group_membership(m.id).data.group_id == group.id
    assert [x.id for x in idc.list_user_group_memberships(TENANCY, user_id=user.id).data] == [m.id]
    dg = idc.create_dynamic_group(M.CreateDynamicGroupDetails(
        compartment_id=TENANCY, name="fns", description="d", matching_rule=f"ALL {{resource.compartment.id = '{comp.id}'}}")).data
    assert idc.get_dynamic_group(dg.id).data.matching_rule.startswith("ALL")
    pol = idc.create_policy(M.CreatePolicyDetails(compartment_id=TENANCY, name="p", description="d",
                                                  statements=["Allow group Devs to read buckets in tenancy"])).data
    assert idc.get_policy(pol.id).data.statements == ["Allow group Devs to read buckets in tenancy"]
    assert [p.name for p in idc.list_policies(TENANCY).data] == ["p"]
    idc.update_user(user.id, M.UpdateUserDetails(description="dev2"))
    assert idc.get_user(user.id).data.description == "dev2"
    assert [u.name for u in idc.list_users(TENANCY).data] == ["dev"]
    assert [g.name for g in idc.list_groups(TENANCY).data] == ["Devs"]
    assert [d.name for d in idc.list_dynamic_groups(TENANCY).data] == ["fns"]

    # Policy evaluation (audit mode): Devs may read buckets but not create them.
    ucfg, usig = signer(tmp_path, user.id)
    os_ = oci.object_storage.ObjectStorageClient(ucfg, signer=usig, service_endpoint=mcle_oci)
    explain = lambda r: requests.get(f"{mcle_oci}/_mcle/iam/explain", params={"request_id": r.headers["opc-request-id"]}).json()["outcome"]
    ns = os_.get_namespace().data
    created = os_.create_bucket(ns, oci.object_storage.models.CreateBucketDetails(name="b", compartment_id=TENANCY))
    denied = explain(created)
    assert denied["label"] == "would-deny" and "BUCKET_CREATE" in denied["decision"]["reason"]
    requests.post(f"{mcle_oci}/_mcle/iam/mode", json={"mode": "enforce"})
    try:
        with pytest.raises(oci.exceptions.ServiceError) as e:
            os_.create_bucket(ns, oci.object_storage.models.CreateBucketDetails(name="b2", compartment_id=TENANCY))
    finally:
        requests.post(f"{mcle_oci}/_mcle/iam/mode", json={"mode": "audit"})
    assert e.value.status == 404 and e.value.code == "NotAuthorizedOrNotFound"
    assert explain(os_.get_bucket(ns, "b"))["label"] == "allow"
    idc.update_policy(pol.id, M.UpdatePolicyDetails(statements=["Allow group Devs to manage object-family in compartment app"]))
    assert explain(os_.get_bucket(ns, "b"))["label"] == "would-deny"  # bucket is in the tenancy, not `app`

    idc.delete_policy(pol.id)
    with pytest.raises(oci.exceptions.ServiceError) as e:
        idc.delete_group(group.id)
    assert e.value.status == 409
    idc.remove_user_from_group(m.id)
    for f, i in [(idc.delete_group, group.id), (idc.delete_user, user.id), (idc.delete_dynamic_group, dg.id), (idc.delete_compartment, comp.id)]:
        f(i)
    with pytest.raises(oci.exceptions.ServiceError) as e:
        idc.get_user(user.id)
    assert e.value.status == 404
