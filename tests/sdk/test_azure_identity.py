# verifies(L2): azure/entra: openidConfiguration, openidConfigurationV1, instanceDiscovery, token, tokenV1, keys, keysV1
# verifies(L2): azure/managedidentity: imdsToken, appServiceToken
import base64
import json

import jwt
import pytest
import requests
from azure.identity import ClientAssertionCredential, ClientSecretCredential, ManagedIdentityCredential
from azure.mgmt.resource.resources import ResourceManagementClient

SUB = "00000000-0000-0000-0000-000000000000"
TENANT = "11111111-1111-1111-1111-111111111111"
ARM = "https://management.azure.com/.default"


def claims(token):
    body = token.split(".")[1]
    return json.loads(base64.urlsafe_b64decode(body + "=" * (-len(body) % 4)))


@pytest.fixture
def https(mcle_https, monkeypatch):
    url, bundle = mcle_https
    monkeypatch.setenv("REQUESTS_CA_BUNDLE", bundle)
    return url


def arm(url, cred):
    return ResourceManagementClient(cred, SUB, base_url=url, credential_scopes=[ARM])


def test_client_secret_credential_reaches_arm(https):
    url = https
    cred = ClientSecretCredential(TENANT, "app-1", "s3cret", authority=url, disable_instance_discovery=True)
    tok = cred.get_token(ARM)
    c = claims(tok.token)
    assert (c["appid"], c["tid"], c["aud"]) == ("app-1", TENANT, "https://management.azure.com")
    client = arm(url, cred)
    assert client.resource_groups.create_or_update("idrg", {"location": "eastus"}).name == "idrg"


def test_bad_secret_and_federated_assertion(https):
    url = https
    r = requests.post(f"{url}/{TENANT}/oauth2/v2.0/token", data={
        "grant_type": "client_credentials", "client_id": "app-1", "scope": ARM}, headers={"x-client-sku": "MSAL.Python"})
    assert (r.status_code, r.json()["error"], r.json()["error_codes"]) == (401, "invalid_client", [7000215])
    head = base64.urlsafe_b64encode(b'{"alg":"none"}').rstrip(b"=").decode()
    body = base64.urlsafe_b64encode(b'{"iss":"https://token.actions.githubusercontent.com","sub":"repo:o/r"}').rstrip(b"=").decode()
    cred = ClientAssertionCredential(TENANT, "app-2", lambda: f"{head}.{body}.", authority=url, disable_instance_discovery=True)
    c = claims(cred.get_token(ARM).token)
    assert (c["appid"], c["fed_sub"]) == ("app-2", "repo:o/r")


def test_app_service_managed_identity(https, monkeypatch):
    url = https
    monkeypatch.setenv("IDENTITY_ENDPOINT", f"{url}/msi/token")
    monkeypatch.setenv("IDENTITY_HEADER", "h")
    cred = ManagedIdentityCredential()
    c = claims(cred.get_token(ARM).token)
    assert c["aud"] == "https://management.azure.com"
    assert arm(url, cred).resource_groups.check_existence("nope") is False


def test_imds_token(mcle):
    q = {"api-version": "2018-02-01", "resource": "https://vault.azure.net"}
    assert requests.get(f"{mcle}/metadata/identity/oauth2/token", params=q).status_code == 400
    r = requests.get(f"{mcle}/metadata/identity/oauth2/token", params=q, headers={"Metadata": "true"}).json()
    assert r["token_type"] == "Bearer" and claims(r["access_token"])["aud"] == "https://vault.azure.net"


def test_v1_endpoints(mcle):
    h = {"x-client-sku": "MSAL.Python"}
    oidc = requests.get(f"{mcle}/{TENANT}/.well-known/openid-configuration", headers=h).json()
    assert oidc["issuer"] == f"https://sts.windows.net/{TENANT}/"
    assert oidc["token_endpoint"].endswith(f"/{TENANT}/oauth2/token")
    assert oidc["jwks_uri"].endswith(f"/{TENANT}/discovery/keys")
    assert requests.get(oidc["jwks_uri"]).json()["keys"][0]["alg"] == "RS256"
    r = requests.post(oidc["token_endpoint"], headers=h, data={
        "grant_type": "client_credentials", "client_id": "app-3", "client_secret": "x",
        "resource": "https://vault.azure.net"}).json()
    assert r["resource"] == "https://vault.azure.net" and int(r["expires_on"]) > 0
    assert claims(r["access_token"])["appid"] == "app-3"


def test_access_token_verifies_with_discovered_keys(https, mcle_https):
    url, bundle = mcle_https
    oidc = requests.get(f"{url}/{TENANT}/v2.0/.well-known/openid-configuration",
                        headers={"x-client-sku": "MSAL.Python"}).json()
    jwks = requests.get(oidc["jwks_uri"]).json()
    cred = ClientSecretCredential(TENANT, "app-4", "s3cret", authority=url, disable_instance_discovery=True)
    token = cred.get_token(ARM).token
    header = jwt.get_unverified_header(token)
    assert header["alg"] == "RS256"
    key = jwt.PyJWKSet.from_dict(jwks)[header["kid"]].key
    c = jwt.decode(token, key, algorithms=["RS256"], audience="https://management.azure.com")
    assert c["appid"] == "app-4"
    with pytest.raises(jwt.InvalidAudienceError):
        jwt.decode(token, key, algorithms=["RS256"], audience="https://vault.azure.net")
    head, body, sig = token.split(".")
    other = ("B" if sig[0] == "A" else "A") + sig[1:]
    with pytest.raises(jwt.InvalidSignatureError):
        jwt.decode(f"{head}.{body}.{other}", key, algorithms=["RS256"], audience="https://management.azure.com")
