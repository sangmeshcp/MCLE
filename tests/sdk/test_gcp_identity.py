# verifies(L2): gcp/oauth2: token, tokeninfo, certs
# verifies(L2): gcp/oauth2: tokeninfoV2Post, tokeninfoPost
# verifies(L2): gcp/metadata: ping, projectId, serviceAccountEmail, serviceAccountToken, serviceAccount, universeDomain
# verifies(L2): gcp/sts: token
# verifies(L2): gcp/iamcredentials: projects.serviceAccounts.generateAccessToken
# verifies(L2): gcp/iamcredentials: projects.serviceAccounts.generateIdToken
# verifies(L2): gcp/metadata: numericProjectId, instanceId, zone, listServiceAccounts, serviceAccountScopes, serviceAccountIdentity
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
from conftest import start
from google.api_core.client_options import ClientOptions
from google.auth import identity_pool, impersonated_credentials
from google.auth.transport.requests import Request
from google.cloud import iam_credentials_v1, resourcemanager_v3, secretmanager
from googleapiclient.discovery import build
from google.oauth2 import credentials as oauth2_credentials
from google.oauth2 import id_token, service_account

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


def test_tokeninfo_by_post(mcle):
    send = Request()
    token = requests.get(f"{mcle}/computeMetadata/v1/instance/service-accounts/default/token",
                         headers={"Metadata-Flavor": "Google"}).json()["access_token"]
    got = send(url=f"{mcle}/tokeninfo?access_token={token}", method="POST")
    assert got.status == 200 and json.loads(got.data)["email"].endswith(".iam.gserviceaccount.com")
    bad = send(url=f"{mcle}/tokeninfo?access_token=nope", method="POST")
    assert bad.status == 400 and json.loads(bad.data)["error"] == "invalid_token"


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


@pytest.fixture
def fresh_mcle():
    """An emulator of its own, so that the request log holds only this test's calls."""
    yield from start()


def logged(url, service):
    log = requests.get(f"{url}/_mcle/requests").json()
    return {e["op"] for e in log if e["service"] == service and e["status"] == 200}


def verified_claims(url, token, audience):
    return id_token.verify_token(token, Request(), audience, certs_url=f"{url}/oauth2/v3/certs")


def user_credentials(url, scope=""):
    token = requests.post(f"{url}/token", data={"grant_type": "refresh_token", "refresh_token": "r", "scope": scope})
    return oauth2_credentials.Credentials(token.json()["access_token"])


def rest_client(cls, url):
    return cls(transport="rest", credentials=user_credentials(url), client_options=ClientOptions(api_endpoint=url))


def test_compute_metadata_with_google_auth(fresh_mcle):
    hostport = fresh_mcle.split("://", 1)[1]
    env = {"PATH": os.environ.get("PATH", ""), "HOME": "/nonexistent",
           "GCE_METADATA_HOST": hostport, "GCE_METADATA_IP": hostport}
    # google-auth reads the metadata host when it is imported, hence the subprocess. Paths it has
    # no helper for go through its `_metadata.get`.
    code = """
import json
from google.auth.compute_engine import IDTokenCredentials, _metadata
from google.auth.transport.requests import Request
r = Request()
out = {k: _metadata.get(r, p) for k, p in {
    "number": "project/numeric-project-id", "id": "instance/id", "zone": "instance/zone",
    "accounts": "instance/service-accounts/", "scopes": "instance/service-accounts/default/scopes"}.items()}
out["info"] = _metadata.get_service_account_info(r)
c = IDTokenCredentials(r, "https://svc.example", use_metadata_identity_endpoint=True)
c.refresh(r)
out["token"] = c.token
print(json.dumps(out, default=str))
"""
    done = subprocess.run([sys.executable, "-c", code], env=env, capture_output=True, text=True, check=True)
    out = json.loads(done.stdout)
    email = out["info"]["email"]
    assert email == "mcle-default@mcle-project.iam.gserviceaccount.com"
    number = str(out["number"])
    assert number.isdigit() and len(number) == 12
    assert str(out["id"]).isdigit()
    assert out["zone"] == f"projects/{number}/zones/us-central1-a"
    project = rest_client(resourcemanager_v3.ProjectsClient, fresh_mcle).get_project(name="projects/mcle-project")
    assert project.name == f"projects/{number}"
    assert out["accounts"].splitlines() == ["default/", f"{email}/"]
    assert out["scopes"].splitlines() == out["info"]["scopes"] == SCOPES
    claims = verified_claims(fresh_mcle, out["token"], "https://svc.example")
    assert claims["iss"] == "https://accounts.google.com"
    assert claims["email"] == email
    assert claims["exp"] - claims["iat"] == 3600
    assert logged(fresh_mcle, "metadata") >= {
        "numericProjectId", "instanceId", "zone", "listServiceAccounts", "serviceAccountScopes",
        "serviceAccountIdentity"}


def test_generate_id_token(fresh_mcle):
    creds = user_credentials(fresh_mcle)
    target = "invoker@p.iam.gserviceaccount.com"
    client = iam_credentials_v1.IAMCredentialsClient(
        transport="rest", credentials=creds, client_options=ClientOptions(api_endpoint=fresh_mcle))

    def claims_of(email, **options):
        request = {"name": f"projects/-/serviceAccounts/{email}", "audience": "https://svc.example", **options}
        return verified_claims(fresh_mcle, client.generate_id_token(request=request).token, "https://svc.example")

    claims = claims_of(target, include_email=True)
    assert claims["email"] == target and claims["email_verified"] is True
    assert claims["iss"] == "https://accounts.google.com"
    assert claims["exp"] - claims["iat"] == 3600
    for options in ({}, {"include_email": False}):
        without = claims_of(target, **options)
        assert "email" not in without and "email_verified" not in without
        assert without["sub"] == claims["sub"]
    assert claims["sub"].isdigit() and len(claims["sub"]) == 21
    assert claims_of("other@p.iam.gserviceaccount.com")["sub"] != claims["sub"]

    iam = build("iam", "v1", credentials=creds, static_discovery=True,
                client_options=ClientOptions(api_endpoint=fresh_mcle))
    account = iam.projects().serviceAccounts().create(name="projects/p", body={"accountId": "registered"}).execute()
    assert claims_of(account["email"])["sub"] == account["uniqueId"]

    anonymous = requests.post(f"{fresh_mcle}/v1/projects/-/serviceAccounts/{target}:generateIdToken",
                              json={"audience": "https://svc.example"})
    assert anonymous.status_code == 401
    assert logged(fresh_mcle, "iamcredentials") == {"projects.serviceAccounts.generateIdToken"}


def test_tokeninfo_v2_with_the_discovery_client(fresh_mcle):
    def tokeninfo(scope):
        creds = user_credentials(fresh_mcle, scope)
        api = build("oauth2", "v2", credentials=creds, static_discovery=True,
                    client_options=ClientOptions(api_endpoint=fresh_mcle))
        return creds.token, api.tokeninfo(access_token=creds.token).execute()

    token, info = tokeninfo("openid email")
    assert set(info) == {"issued_to", "audience", "user_id", "scope", "expires_in", "email", "verified_email"}
    assert info["email"] == info["audience"] == info["issued_to"] == "mcle-user@example.com"
    assert info["scope"] == "openid email" and info["verified_email"] is True
    assert 3500 < info["expires_in"] <= 3600
    userinfo = requests.get(f"{fresh_mcle}/v1/userinfo", headers={
        "Authorization": f"Bearer {token}", "Host": "openidconnect.googleapis.com"}).json()
    assert info["user_id"] == userinfo["sub"]
    _, info = tokeninfo("https://www.googleapis.com/auth/cloud-platform")
    assert "email" not in info and "verified_email" not in info
    assert "tokeninfoV2Post" in logged(fresh_mcle, "oauth2")


def test_unknown_path_is_not_taken_for_a_function_call(fresh_mcle):
    r = requests.post(f"{fresh_mcle}/oauth2/v2/nothing", headers={"x-goog-api-client": "test"})
    assert r.status_code == 501
    log = requests.get(f"{fresh_mcle}/_mcle/requests").json()
    assert [e["service"] for e in log if e["level"] == "L0"] == ["<unknown>"]
