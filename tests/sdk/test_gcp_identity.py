# verifies(L2): gcp/oauth2: token, tokeninfo, certs
# verifies(L2): gcp/metadata: ping, projectId, serviceAccountEmail, serviceAccountToken, serviceAccount, universeDomain
# verifies(L2): gcp/sts: token
# verifies(L2): gcp/iamcredentials: projects.serviceAccounts.generateAccessToken
import base64
import json
import os
import subprocess
import sys

import jwt
import pytest
import requests
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa
from google.api_core.client_options import ClientOptions
from google.auth import identity_pool, impersonated_credentials
from google.auth.transport.requests import Request
from google.cloud import secretmanager
from google.oauth2 import service_account

SCOPES = ["https://www.googleapis.com/auth/cloud-platform"]


def email_of(mcle, token):
    return requests.get(f"{mcle}/tokeninfo", params={"access_token": token}).json()["email"]


def usable(mcle, creds, secret_id):
    c = secretmanager.SecretManagerServiceClient(
        transport="rest", credentials=creds, client_options=ClientOptions(api_endpoint=mcle))
    assert c.create_secret(request={"parent": "projects/idt", "secret_id": secret_id, "secret": {}}).name


@pytest.fixture
def https(mcle_https, monkeypatch):
    """google-auth 2.63.3+ accepts only HTTPS IAM Credentials endpoints."""
    url, bundle = mcle_https
    monkeypatch.setenv("REQUESTS_CA_BUNDLE", bundle)
    return url


@pytest.fixture
def sa_creds(mcle):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048).private_bytes(
        serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()).decode()
    info = {"type": "service_account", "project_id": "p", "private_key_id": "k1", "private_key": key,
            "client_email": "app@p.iam.gserviceaccount.com", "client_id": "1", "token_uri": f"{mcle}/token"}
    c = service_account.Credentials.from_service_account_info(info, scopes=SCOPES)
    c.refresh(Request())
    return c


def test_service_account_key(mcle, sa_creds):
    assert sa_creds.token.startswith("ya29.")
    assert email_of(mcle, sa_creds.token) == "app@p.iam.gserviceaccount.com"
    usable(mcle, sa_creds, "sakey")


def test_impersonation(mcle, https, sa_creds):
    target = "deployer@p.iam.gserviceaccount.com"
    imp = impersonated_credentials.Credentials(
        source_credentials=sa_creds, target_principal=target, target_scopes=SCOPES,
        iam_endpoint_override=f"{https}/v1/projects/-/serviceAccounts/{target}:generateAccessToken")
    imp.refresh(Request())
    assert email_of(mcle, imp.token) == target
    usable(mcle, imp, "impersonated")


def test_workload_identity_federation(mcle, https, tmp_path):
    b = lambda d: base64.urlsafe_b64encode(json.dumps(d).encode()).decode().rstrip("=")
    token_file = tmp_path / "oidc"
    token_file.write_text(f"{b({'alg': 'none'})}.{b({'iss': 'https://token.actions.githubusercontent.com', 'sub': 'repo:o/r'})}.")
    aud = "//iam.googleapis.com/projects/123/locations/global/workloadIdentityPools/gh/providers/actions"
    info = {"type": "external_account", "audience": aud, "token_url": f"{mcle}/v1/token",
            "subject_token_type": "urn:ietf:params:oauth:token-type:jwt", "credential_source": {"file": str(token_file)}}
    fed = identity_pool.Credentials.from_info(info, scopes=SCOPES)
    fed.refresh(Request())
    assert email_of(mcle, fed.token) == \
        "principal://iam.googleapis.com/projects/123/locations/global/workloadIdentityPools/gh/subject/repo:o/r"
    info["service_account_impersonation_url"] = \
        f"{https}/v1/projects/-/serviceAccounts/ci@p.iam.gserviceaccount.com:generateAccessToken"
    imp = identity_pool.Credentials.from_info(info, scopes=SCOPES)
    imp.refresh(Request())
    assert email_of(mcle, imp.token) == "ci@p.iam.gserviceaccount.com"
    usable(mcle, imp, "wif")


def test_default_credentials_from_metadata_server(mcle):
    hostport = mcle.split("://", 1)[1]
    env = {"PATH": os.environ.get("PATH", ""), "HOME": "/nonexistent",
           "GCE_METADATA_HOST": hostport, "GCE_METADATA_IP": hostport}
    code = ("import google.auth; from google.auth.transport.requests import Request; "
            "c, p = google.auth.default(); c.refresh(Request()); "
            "print(type(c).__module__, p, c.service_account_email, c.token, c.universe_domain)")
    out = subprocess.run([sys.executable, "-c", code], env=env, capture_output=True, text=True, check=True)
    module, project, email, token, universe = out.stdout.split()
    assert universe == "googleapis.com"
    assert module == "google.auth.compute_engine.credentials"
    assert project == "mcle-project"
    assert email == "mcle-default@mcle-project.iam.gserviceaccount.com"
    assert email_of(mcle, token) == email


def test_oauth_errors_use_oauth_envelope(mcle):
    r = requests.post(f"{mcle}/token", data={"grant_type": "password"})
    assert r.status_code == 400
    assert r.json()["error"] == "unsupported_grant_type"
    assert requests.get(f"{mcle}/tokeninfo", params={"access_token": "nope"}).json()["error"] == "invalid_token"


def test_id_token_verifies_with_served_certs(mcle):
    url = f"{mcle}/computeMetadata/v1/instance/service-accounts/default/identity"
    token = requests.get(url, params={"audience": "https://svc.example"}, headers={"Metadata-Flavor": "Google"}).text
    header = jwt.get_unverified_header(token)
    assert header["alg"] == "RS256"
    jwks = requests.get(f"{mcle}/oauth2/v3/certs").json()
    key = jwt.PyJWKSet.from_dict(jwks)[header["kid"]].key
    claims = jwt.decode(token, key, algorithms=["RS256"], audience="https://svc.example")
    assert claims["email"] == "mcle-default@mcle-project.iam.gserviceaccount.com"
    with pytest.raises(jwt.InvalidAudienceError):
        jwt.decode(token, key, algorithms=["RS256"], audience="https://other.example")
