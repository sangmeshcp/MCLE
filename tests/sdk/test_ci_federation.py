# CI OIDC federation with signatures verified against MCLE_OIDC_JWKS (DESIGN.md §9.1).
import base64
import json
import time

import boto3
import pytest
import requests
from azure.identity import ClientAssertionCredential
from botocore.exceptions import ClientError
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import padding, rsa
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import ContainerAuthenticator

from conftest import start

ISS = "https://token.actions.githubusercontent.com"
SUB = "repo:o/r:ref:refs/heads/main"
KEY = rsa.generate_private_key(public_exponent=65537, key_size=2048)


def b64(b):
    return base64.urlsafe_b64encode(b).rstrip(b"=").decode()


def token(signed=True, iss=ISS):
    now = int(time.time())
    claims = {"iss": iss, "sub": SUB, "aud": "sts.amazonaws.com", "iat": now, "exp": now + 300}
    head = b64(json.dumps({"alg": "RS256" if signed else "none", "kid": "gh1"}).encode())
    body = b64(json.dumps(claims).encode())
    sig = KEY.sign(f"{head}.{body}".encode(), padding.PKCS1v15(), hashes.SHA256()) if signed else b""
    return f"{head}.{body}.{b64(sig)}"


@pytest.fixture(scope="module")
def verifying(tmp_path_factory):
    n = KEY.public_key().public_numbers()
    to_b = lambda i: i.to_bytes((i.bit_length() + 7) // 8, "big")
    jwks = {"keys": [{"kty": "RSA", "kid": "gh1", "alg": "RS256", "n": b64(to_b(n.n)), "e": b64(to_b(n.e))}]}
    d = tmp_path_factory.mktemp("oidc")
    (d / "gh.json").write_text(json.dumps(jwks))
    (d / "trusted.json").write_text(json.dumps({ISS: str(d / "gh.json")}))
    yield from start({"MCLE_OIDC_JWKS": str(d / "trusted.json")})


@pytest.mark.parametrize("claims,ok", [({}, True), ({"signed": False}, False), ({"iss": "https://evil"}, False)])
def test_aws_web_identity(verifying, claims, ok):
    tok = token(**claims)
    sts = boto3.client("sts", endpoint_url=verifying, region_name="us-east-1",
                       aws_access_key_id="x", aws_secret_access_key="x")
    call = lambda: sts.assume_role_with_web_identity(RoleArn="arn:aws:iam::1:role/gha", RoleSessionName="ci",
                                                     WebIdentityToken=tok)
    if ok:
        assert call()["SubjectFromWebIdentityToken"] == SUB
    else:
        with pytest.raises(ClientError, match="InvalidIdentityToken"):
            call()


@pytest.mark.parametrize("ok", [True, False])
def test_gcp_workload_identity(verifying, ok):
    r = requests.post(f"{verifying}/v1/token", data={
        "grant_type": "urn:ietf:params:oauth:grant-type:token-exchange",
        "audience": "//iam.googleapis.com/projects/1/locations/global/workloadIdentityPools/gh/providers/a",
        "subject_token_type": "urn:ietf:params:oauth:token-type:jwt", "subject_token": token(signed=ok),
        "requested_token_type": "urn:ietf:params:oauth:token-type:access_token",
        "scope": "https://www.googleapis.com/auth/cloud-platform"})
    assert r.status_code == (200 if ok else 400)


@pytest.mark.parametrize("ok", [True, False])
def test_azure_federated_credential(verifying, ok):
    r = requests.post(f"{verifying}/11111111-1111-1111-1111-111111111111/oauth2/v2.0/token",
                      headers={"x-client-sku": "MSAL.Python"}, data={
                          "grant_type": "client_credentials", "client_id": "app",
                          "scope": "https://management.azure.com/.default",
                          "client_assertion_type": "urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
                          "client_assertion": token(signed=ok)})
    assert r.status_code == (200 if ok else 400)


@pytest.mark.parametrize("ok", [True, False])
def test_ibm_trusted_profile(verifying, tmp_path, ok):
    cr = tmp_path / "cr"
    cr.write_text(token(signed=ok))
    auth = ContainerAuthenticator(cr_token_filename=str(cr), iam_profile_name="ci", url=verifying)
    if ok:
        assert auth.token_manager.get_token()
    else:
        with pytest.raises(ApiException):
            auth.token_manager.get_token()
