import base64
import json
import time

import oci
import pytest
import requests
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

from conftest import start

TENANCY = "ocid1.tenancy.oc1..limits"
FP = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
CFG = {"region": "us-ashburn-1"}
M = oci.identity.models
OS = oci.object_storage.models


def pem():
    return rsa.generate_private_key(public_exponent=65537, key_size=2048).private_bytes(
        serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()).decode()


def user_signer(tmp_path, user):
    key = tmp_path / f"{user[-8:]}.pem"
    key.write_text(pem())
    cfg = {"region": "us-ashburn-1", "tenancy": TENANCY, "user": user, "fingerprint": FP, "key_file": str(key)}
    return cfg, oci.signer.Signer(TENANCY, user, FP, str(key))


def unsigned_jwt(claims):
    enc = lambda d: base64.urlsafe_b64encode(json.dumps(d).encode()).rstrip(b"=").decode()
    return f"{enc({'alg': 'none'})}.{enc(claims)}."


@pytest.fixture(scope="module")
def url():
    yield from start()


def label(url, resp):
    rid = resp.headers["opc-request-id"]
    return requests.get(f"{url}/_mcle/iam/explain", params={"request_id": rid}).json()["outcome"]["label"]


def admin(url, tmp_path):
    cfg, sig = user_signer(tmp_path, "ocid1.user.oc1..admin")
    return (oci.identity.IdentityClient(cfg, signer=sig, service_endpoint=url),
            oci.object_storage.ObjectStorageClient(cfg, signer=sig, service_endpoint=url))


def test_dynamic_group_matching_rules(url, tmp_path, monkeypatch):
    idc, _ = admin(url, tmp_path)
    dg = idc.create_dynamic_group(M.CreateDynamicGroupDetails(
        compartment_id=TENANCY, name="instances", description="d",
        matching_rule="ANY {instance.compartment.id = 'ocid1.compartment.oc1..mcle'}")).data
    fns = idc.create_dynamic_group(M.CreateDynamicGroupDetails(
        compartment_id=TENANCY, name="fns", description="d",
        matching_rule="ALL {resource.type = 'fnfunc', resource.compartment.id = 'ocid1.compartment.oc1..c'}")).data
    idc.create_policy(M.CreatePolicyDetails(compartment_id=TENANCY, name="dg", description="d", statements=[
        "Allow dynamic-group instances to manage buckets in tenancy",
        "Allow dynamic-group fns to read objectstorage-namespaces in tenancy",
    ]))

    monkeypatch.setenv("OCI_METADATA_BASE_URL", f"{url}/opc/v2")
    ip = oci.object_storage.ObjectStorageClient(
        CFG, signer=oci.auth.signers.InstancePrincipalsSecurityTokenSigner(federation_endpoint=f"{url}/v1/x509"),
        service_endpoint=url)
    ns = ip.get_namespace()
    assert label(url, ns) == "would-deny"  # namespaces aren't granted to instances
    made = ip.create_bucket(ns.data, OS.CreateBucketDetails(name="ip-bucket", compartment_id=TENANCY))
    assert label(url, made) == "allow"
    idc.update_dynamic_group(dg.id, M.UpdateDynamicGroupDetails(
        matching_rule="ANY {instance.compartment.id = 'ocid1.compartment.oc1..other'}"))
    assert label(url, ip.get_bucket(ns.data, "ip-bucket")) == "would-deny"

    now = int(time.time())
    for res_type, expected in [("fnfunc", "allow"), ("computecontainerinstance", "would-deny")]:
        monkeypatch.setenv("OCI_RESOURCE_PRINCIPAL_VERSION", "2.2")
        monkeypatch.setenv("OCI_RESOURCE_PRINCIPAL_RPST", unsigned_jwt({
            "sub": "ocid1.fnfunc.oc1..f", "res_tenant": TENANCY, "res_type": res_type,
            "res_compartment": "ocid1.compartment.oc1..c", "iat": now, "exp": now + 3600}))
        monkeypatch.setenv("OCI_RESOURCE_PRINCIPAL_PRIVATE_PEM", pem())
        monkeypatch.setenv("OCI_RESOURCE_PRINCIPAL_REGION", "us-ashburn-1")
        rp = oci.object_storage.ObjectStorageClient(
            CFG, signer=oci.auth.signers.get_resource_principals_signer(), service_endpoint=url)
        assert label(url, rp.get_namespace()) == expected
    idc.delete_dynamic_group(fns.id)


def test_where_clauses_and_tag_conditions(url, tmp_path):
    idc, store = admin(url, tmp_path)
    group = idc.create_group(M.CreateGroupDetails(compartment_id=TENANCY, name="Devs", description="d")).data
    user = idc.create_user(M.CreateUserDetails(compartment_id=TENANCY, name="dev", description="d")).data
    idc.add_user_to_group(M.AddUserToGroupDetails(user_id=user.id, group_id=group.id))
    idc.create_policy(M.CreatePolicyDetails(compartment_id=TENANCY, name="devs", description="d", statements=[
        "Allow group Devs to read objectstorage-namespaces in tenancy",
        "Allow group Devs to manage objects in tenancy where target.bucket.name = /logs-*/",
        "Allow group Devs to read buckets in tenancy where target.resource.tag.ops.env = 'dev'",
        "Allow group Devs to manage buckets in tenancy where ALL {request.permission = 'BUCKET_UPDATE', request.region = 'iad'}",
    ]))
    ns = store.get_namespace().data
    for name, env in [("logs-1", "dev"), ("secrets-1", "prod")]:
        store.create_bucket(ns, OS.CreateBucketDetails(name=name, compartment_id=TENANCY,
                                                       defined_tags={"ops": {"env": env}}))

    cfg, sig = user_signer(tmp_path, user.id)
    dev = oci.object_storage.ObjectStorageClient(cfg, signer=sig, service_endpoint=url)
    assert label(url, dev.put_object(ns, "logs-1", "a.txt", b"hi")) == "allow"
    assert label(url, dev.put_object(ns, "secrets-1", "a.txt", b"hi")) == "would-deny"
    assert label(url, dev.get_bucket(ns, "logs-1")) == "allow"
    assert label(url, dev.get_bucket(ns, "secrets-1")) == "would-deny"
    assert label(url, dev.update_bucket(ns, "logs-1", OS.UpdateBucketDetails(freeform_tags={"x": "y"}))) == "allow"
    assert label(url, dev.delete_object(ns, "secrets-1", "a.txt")) == "would-deny"

    requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"})
    try:
        dev.put_object(ns, "logs-1", "b.txt", b"ok")
        with pytest.raises(oci.exceptions.ServiceError) as e:
            dev.put_object(ns, "secrets-1", "b.txt", b"no")
    finally:
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": "audit"})
    assert e.value.status == 404 and e.value.code == "NotAuthorizedOrNotFound"
