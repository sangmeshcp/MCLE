# verifies(L2): oci/imds: GetInstance, GetRegion, GetCanonicalRegionName, GetLeafCertificate, GetLeafKey, GetIntermediateCertificate
# verifies(L2): oci/auth: FederateX509
import base64
import json
import time

import oci
import requests
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

INSTANCE = "ocid1.instance.oc1.iad.mcle"
CFG = {"region": "us-ashburn-1"}


def store(mcle, signer):
    return oci.object_storage.ObjectStorageClient(CFG, signer=signer, service_endpoint=mcle)


def created_by(mcle, signer, bucket):
    c = store(mcle, signer)
    ns = c.get_namespace().data
    details = oci.object_storage.models.CreateBucketDetails(name=bucket, compartment_id="ocid1.compartment.oc1..c")
    return c.create_bucket(ns, details).data.created_by


def unsigned_jwt(claims):
    enc = lambda d: base64.urlsafe_b64encode(json.dumps(d).encode()).rstrip(b"=").decode()
    return f"{enc({'alg': 'none'})}.{enc(claims)}."


def test_instance_principal(mcle, monkeypatch):
    monkeypatch.setenv("OCI_METADATA_BASE_URL", f"{mcle}/opc/v2")
    assert requests.get(f"{mcle}/opc/v2/instance/region").status_code == 401
    inst = requests.get(f"{mcle}/opc/v2/instance/", headers={"Authorization": "Bearer Oracle"}).json()
    assert inst["id"] == INSTANCE

    signer = oci.auth.signers.InstancePrincipalsSecurityTokenSigner(federation_endpoint=f"{mcle}/v1/x509")
    assert signer.tenancy_id == "ocid1.tenancy.oc1..mcle" and signer.region == "us-ashburn-1"
    claims = signer.federation_client.security_token.get_jwt()
    assert claims["sub"] == INSTANCE and claims["exp"] > time.time()
    assert created_by(mcle, signer, "ip-bucket") == INSTANCE


def test_resource_principal_and_session_token(mcle, monkeypatch, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    pem = key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                            serialization.NoEncryption()).decode()
    now = int(time.time())
    rpst = unsigned_jwt({"sub": "ocid1.fnfunc.oc1..f", "res_tenant": "ocid1.tenancy.oc1..t",
                         "res_compartment": "ocid1.compartment.oc1..c", "iat": now, "exp": now + 3600})
    monkeypatch.setenv("OCI_RESOURCE_PRINCIPAL_VERSION", "2.2")
    monkeypatch.setenv("OCI_RESOURCE_PRINCIPAL_RPST", rpst)
    monkeypatch.setenv("OCI_RESOURCE_PRINCIPAL_PRIVATE_PEM", pem)
    monkeypatch.setenv("OCI_RESOURCE_PRINCIPAL_REGION", "us-ashburn-1")
    rp = oci.auth.signers.get_resource_principals_signer()
    assert created_by(mcle, rp, "rp-bucket") == "ocid1.fnfunc.oc1..f"

    token = unsigned_jwt({"sub": "ocid1.user.oc1..u", "tenant": "ocid1.tenancy.oc1..t", "ptype": "user",
                          "iat": now, "exp": now + 3600})
    st = oci.auth.signers.SecurityTokenSigner(token, oci.signer.load_private_key(pem, None))
    assert created_by(mcle, st, "st-bucket") == "ocid1.user.oc1..u"
