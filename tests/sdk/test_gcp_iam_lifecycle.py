# verifies(L2): gcp/iam: projects.serviceAccounts.disable, projects.serviceAccounts.enable, projects.serviceAccounts.undelete, projects.serviceAccounts.update, projects.serviceAccounts.delete
# verifies(L2): gcp/iam: projects.serviceAccounts.keys.disable, projects.serviceAccounts.keys.enable, projects.serviceAccounts.keys.upload
# verifies(L2): gcp/iam: projects.roles.delete, projects.roles.undelete, organizations.roles.delete, organizations.roles.undelete
# verifies(L2): gcp/iam: projects.locations.workloadIdentityPools.create, projects.locations.workloadIdentityPools.get, projects.locations.workloadIdentityPools.list, projects.locations.workloadIdentityPools.patch, projects.locations.workloadIdentityPools.delete, projects.locations.workloadIdentityPools.undelete, projects.locations.workloadIdentityPools.operations.get
# verifies(L2): gcp/iam: projects.locations.workloadIdentityPools.providers.create, projects.locations.workloadIdentityPools.providers.get, projects.locations.workloadIdentityPools.providers.list, projects.locations.workloadIdentityPools.providers.patch, projects.locations.workloadIdentityPools.providers.delete, projects.locations.workloadIdentityPools.providers.undelete, projects.locations.workloadIdentityPools.providers.operations.get
"""Service account, key, custom role and workload identity lifecycles through Google's clients."""
import base64
import datetime as dt
import json
import time
from contextlib import contextmanager

import google_auth_httplib2
import httplib2
import pytest
import requests
from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import padding, rsa
from cryptography.x509.oid import NameOID
from google.api_core.client_options import ClientOptions
from google.auth import crypt, identity_pool
from google.auth.credentials import AnonymousCredentials
from google.auth.exceptions import OAuthError, RefreshError
from google.auth.transport.requests import Request
from google.oauth2 import credentials as oauth_credentials
from google.oauth2 import service_account
from googleapiclient.discovery import build
from googleapiclient.errors import HttpError

from conftest import start

P = "lifeproj"
SCOPES = ["https://www.googleapis.com/auth/cloud-platform"]


@pytest.fixture(scope="module")
def url():
    yield from start()


def client(url, token=None, api="iam", version="v1"):
    creds = oauth_credentials.Credentials(token) if token else AnonymousCredentials()
    http = google_auth_httplib2.AuthorizedHttp(creds, httplib2.Http(proxy_info=None))
    return build(api, version, http=http, client_options=ClientOptions(api_endpoint=url), static_discovery=True)


@contextmanager
def enforced(url):
    requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"}).raise_for_status()
    try:
        yield
    finally:
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": "audit"}).raise_for_status()


def status(call):
    with pytest.raises(HttpError) as err:
        call.execute()
    return err.value.resp.status, json.loads(err.value.content)["error"]["status"]


def account(url, name, project=P):
    sas = client(url).projects().serviceAccounts()
    return sas.create(name=f"projects/{project}", body={"accountId": name}).execute()


def key_file(url, sa):
    key = client(url).projects().serviceAccounts().keys().create(name=sa["name"], body={}).execute()
    return key, json.loads(base64.b64decode(key["privateKeyData"]))


def token_for(info):
    creds = service_account.Credentials.from_service_account_info(info, scopes=SCOPES)
    creds.refresh(Request())
    return creds.token


def bind(url, project, *bindings):
    client(url, api="cloudresourcemanager").projects().setIamPolicy(
        resource=project,
        body={"policy": {"bindings": [{"role": r, "members": [m]} for r, m in bindings]}}).execute()


def test_disable_delete_and_undelete_an_account(url):
    sas = client(url).projects().serviceAccounts()
    sa = account(url, "lifecycle")
    _, info = key_file(url, sa)
    token = token_for(info)
    bind(url, P, ("roles/iam.serviceAccountAdmin", f"serviceAccount:{sa['email']}"))

    updated = sas.update(name=sa["name"], body={"displayName": "New", "etag": sa["etag"]}).execute()
    assert updated["displayName"] == "New" and updated["etag"] != sa["etag"]
    assert status(sas.update(name=sa["name"], body={"displayName": "x", "etag": sa["etag"]})) == (409, "ABORTED")

    with enforced(url):
        assert client(url, token).projects().serviceAccounts().get(name=sa["name"]).execute()["email"] == sa["email"]

    assert sas.disable(name=sa["name"], body={}).execute() == {}
    assert sas.get(name=sa["name"]).execute()["disabled"] is True
    with pytest.raises(RefreshError, match="disabled"):
        token_for(info)
    with enforced(url):
        assert status(client(url, token).projects().serviceAccounts().get(name=sa["name"]))[0] == 403
    r = requests.post(f"{url}/v1/projects/-/serviceAccounts/{sa['email']}:generateAccessToken",
                      json={"scope": SCOPES}, headers={"Authorization": f"Bearer {token}"})
    assert r.status_code == 400 and r.json()["error"]["status"] == "FAILED_PRECONDITION"
    sas.enable(name=sa["name"], body={}).execute()
    assert token_for(info)

    sas.delete(name=sa["name"]).execute()
    assert status(sas.get(name=sa["name"]))[0] == 404
    assert sas.list(name=f"projects/{P}").execute().get("accounts", []) == []
    with pytest.raises(RefreshError, match="not found"):
        token_for(info)
    with enforced(url):
        assert status(client(url, token).projects().serviceAccounts().list(name=f"projects/{P}"))[0] == 403
    restored = sas.undelete(name=f"projects/{P}/serviceAccounts/{sa['uniqueId']}", body={}).execute()
    assert restored["restoredAccount"]["email"] == sa["email"]
    assert token_for(info)
    assert status(sas.undelete(name=f"projects/{P}/serviceAccounts/{sa['uniqueId']}", body={}))[0] == 404

    sas.delete(name=sa["name"]).execute()
    again = account(url, "lifecycle")
    assert again["uniqueId"] != sa["uniqueId"]
    assert sas.keys().list(name=again["name"]).execute()["keys"] == []
    assert status(sas.undelete(name=f"projects/{P}/serviceAccounts/{sa['uniqueId']}", body={})) == (400, "FAILED_PRECONDITION")


def certificate(days_from, days_to):
    private = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "external")])
    now = dt.datetime.now(dt.timezone.utc)
    cert = (x509.CertificateBuilder().subject_name(name).issuer_name(name).public_key(private.public_key())
            .serial_number(x509.random_serial_number())
            .not_valid_before(now + dt.timedelta(days=days_from)).not_valid_after(now + dt.timedelta(days=days_to))
            .sign(private, hashes.SHA256()))
    pem = private.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                                serialization.NoEncryption()).decode()
    return base64.b64encode(cert.public_bytes(serialization.Encoding.PEM)).decode(), pem


def test_disable_and_upload_keys(url):
    keys = client(url).projects().serviceAccounts().keys()
    sa = account(url, "keyowner")
    key, info = key_file(url, sa)
    assert keys.disable(name=key["name"], body={}).execute() == {}
    assert keys.get(name=key["name"]).execute()["disabled"] is True
    with pytest.raises(RefreshError, match="JWT Signature"):
        token_for(info)
    keys.enable(name=key["name"], body={}).execute()
    assert token_for(info)
    keys.delete(name=key["name"]).execute()
    with pytest.raises(RefreshError, match="JWT Signature"):
        token_for(info)
    assert status(keys.get(name=key["name"]))[0] == 404

    cert, private = certificate(-1, 30)
    up = keys.upload(name=sa["name"], body={"publicKeyData": cert}).execute()
    assert up["keyOrigin"] == "USER_PROVIDED" and up["keyType"] == "USER_MANAGED"
    assert up["validBeforeTime"] > up["validAfterTime"] and "publicKeyData" not in up
    got = keys.get(name=up["name"], publicKeyType="TYPE_X509_PEM_FILE").execute()
    assert got["publicKeyData"] == cert
    assert [k["name"] for k in keys.list(name=sa["name"]).execute()["keys"]] == [up["name"]]
    own = dict(info, private_key=private, private_key_id=up["name"].rsplit("/", 1)[1])
    assert token_for(own)
    with pytest.raises(RefreshError, match="JWT Signature"):
        token_for(dict(own, private_key=certificate(-1, 1)[1]))

    old, old_private = certificate(-30, -1)
    expired = keys.upload(name=sa["name"], body={"publicKeyData": old}).execute()
    with pytest.raises(RefreshError, match="JWT Signature"):
        token_for(dict(info, private_key=old_private, private_key_id=expired["name"].rsplit("/", 1)[1]))
    for bad in ("bm90IGEgY2VydA==", base64.b64encode(private.encode()).decode()):
        assert status(keys.upload(name=sa["name"], body={"publicKeyData": bad})) == (400, "INVALID_ARGUMENT")


@pytest.mark.parametrize("parent", ["projects/roleproj", "organizations/77"])
def test_delete_and_undelete_a_custom_role(url, parent):
    iam = client(url)
    roles = iam.projects().roles() if parent.startswith("projects/") else iam.organizations().roles()
    role = roles.create(parent=parent, body={"roleId": "viewerRole", "role": {
        "title": "Viewer", "includedPermissions": ["iam.serviceAccounts.get"]}}).execute()
    name = role["name"]
    deleted = roles.delete(name=name).execute()
    assert deleted["deleted"] is True
    assert roles.get(name=name).execute()["deleted"] is True
    assert roles.list(parent=parent).execute().get("roles", []) == []
    listed = roles.list(parent=parent, showDeleted=True, view="FULL").execute()["roles"]
    assert listed[0]["includedPermissions"] == ["iam.serviceAccounts.get"]
    assert "includedPermissions" not in roles.list(parent=parent, showDeleted=True).execute()["roles"][0]
    assert status(roles.delete(name=name)) == (400, "FAILED_PRECONDITION")
    assert status(roles.patch(name=name, updateMask="title", body={"title": "x"})) == (400, "FAILED_PRECONDITION")
    assert status(roles.create(parent=parent, body={"roleId": "viewerRole", "role": {}})) == (409, "ALREADY_EXISTS")
    back = roles.undelete(name=name, body={}).execute()
    assert not back.get("deleted") and back["title"] == "Viewer"
    assert status(roles.undelete(name=name, body={})) == (400, "FAILED_PRECONDITION")
    assert status(roles.create(parent=parent, body={"roleId": "bad", "role": {"includedPermissions": ["x"]}}))[0] == 400


def test_custom_role_in_enforcement(url):
    project = "enforceproj"
    sa = account(url, "rolebound", project)
    _, info = key_file(url, sa)
    token = token_for(info)
    roles = client(url).projects().roles()
    role = roles.create(parent=f"projects/{project}", body={"roleId": "reader", "role": {
        "includedPermissions": ["iam.serviceAccounts.get"]}}).execute()
    bind(url, project, (role["name"], f"serviceAccount:{sa['email']}"))
    mine = client(url, token).projects().serviceAccounts()
    with enforced(url):
        assert mine.get(name=sa["name"]).execute()
        assert status(mine.disable(name=sa["name"], body={}))[0] == 403
        assert status(client(url, token).projects().roles().delete(name=role["name"]))[0] == 403
    roles.delete(name=role["name"]).execute()
    with enforced(url):
        assert status(mine.get(name=sa["name"]))[0] == 403
    roles.undelete(name=role["name"], body={}).execute()
    with enforced(url):
        assert mine.get(name=sa["name"]).execute()
    roles.patch(name=role["name"], updateMask="stage", body={"stage": "DISABLED"}).execute()
    with enforced(url):
        assert status(mine.get(name=sa["name"]))[0] == 403


def test_identity_permissions(url):
    project = "permproj"
    admin, reader = account(url, "idadmin", project), account(url, "idreader", project)
    tokens = {a["email"]: token_for(key_file(url, a)[1]) for a in (admin, reader)}
    bind(url, project,
         ("roles/iam.serviceAccountAdmin", f"serviceAccount:{admin['email']}"),
         ("roles/iam.serviceAccountKeyAdmin", f"serviceAccount:{admin['email']}"),
         ("roles/iam.roleAdmin", f"serviceAccount:{admin['email']}"),
         ("roles/iam.workloadIdentityPoolAdmin", f"serviceAccount:{admin['email']}"),
         ("roles/viewer", f"serviceAccount:{reader['email']}"))
    target = account(url, "idtarget", project)["name"]
    cert = certificate(-1, 1)[0]

    def calls(who):
        iam = client(url, tokens[who["email"]])
        sas, roles = iam.projects().serviceAccounts(), iam.projects().roles()
        pools = iam.projects().locations().workloadIdentityPools()
        return [
            sas.disable(name=target, body={}), sas.enable(name=target, body={}),
            sas.keys().upload(name=target, body={"publicKeyData": cert}),
            roles.create(parent=f"projects/{project}", body={"roleId": "made", "role": {}}),
            roles.delete(name=f"projects/{project}/roles/made"),
            roles.undelete(name=f"projects/{project}/roles/made", body={}),
            pools.create(parent=f"projects/{project}/locations/global", workloadIdentityPoolId="perm-pool", body={}),
            pools.delete(name=f"projects/{project}/locations/global/workloadIdentityPools/perm-pool"),
            pools.undelete(name=f"projects/{project}/locations/global/workloadIdentityPools/perm-pool", body={}),
        ]

    with enforced(url):
        for call in calls(reader):
            assert status(call) == (403, "PERMISSION_DENIED"), call.uri
        for call in calls(admin):
            call.execute()


ISSUER = "https://ci.example.com"
SIGNING = rsa.generate_private_key(public_exponent=65537, key_size=2048)


def b64(b):
    return base64.urlsafe_b64encode(b).rstrip(b"=").decode()


def number(i):
    return b64(i.to_bytes((i.bit_length() + 7) // 8, "big"))


def subject_token(aud, **claims):
    body = {"iss": ISSUER, "sub": "repo:acme/app", "owner": "acme", "aud": aud,
            "exp": int(time.time()) + 300, **claims}
    text = f"{b64(json.dumps({'alg': 'RS256', 'kid': 'k1'}).encode())}.{b64(json.dumps(body).encode())}"
    return f"{text}.{b64(SIGNING.sign(text.encode(), padding.PKCS1v15(), hashes.SHA256()))}"


def exchange(url, tmp_path, audience, token):
    path = tmp_path / "subject"
    path.write_text(token)
    creds = identity_pool.Credentials.from_info({
        "type": "external_account", "audience": audience, "token_url": f"{url}/v1/token",
        "subject_token_type": "urn:ietf:params:oauth:token-type:jwt",
        "credential_source": {"file": str(path)}}, scopes=SCOPES)
    creds.refresh(Request())
    return creds.token


def test_workload_identity_pools_govern_token_exchange(url, tmp_path):
    project = "wifproj"
    locations = client(url).projects().locations()
    pools = locations.workloadIdentityPools()
    parent = f"projects/{project}/locations/global"
    op = pools.create(parent=parent, workloadIdentityPoolId="ci-pool", body={"displayName": "CI"}).execute()
    assert op["done"] and pools.operations().get(name=op["name"]).execute()["done"]
    pool = op["response"]["name"]
    assert status(pools.create(parent=parent, workloadIdentityPoolId="ci-pool", body={}))[0] == 409
    for bad in ("ci", "gcp-pool", "Upper-Case"):
        assert status(pools.create(parent=parent, workloadIdentityPoolId=bad, body={})) == (400, "INVALID_ARGUMENT")

    providers = pools.providers()
    modulus = SIGNING.public_key().public_numbers()
    jwks = json.dumps({"keys": [{"kty": "RSA", "kid": "k1", "n": number(modulus.n), "e": number(modulus.e)}]})
    body = {"oidc": {"issuerUri": ISSUER, "jwksJson": jwks},
            "attributeMapping": {"google.subject": "assertion.sub", "attribute.owner": "assertion.owner"},
            "attributeCondition": "attribute.owner == 'acme'"}
    for wrong in ({}, {"oidc": {"issuerUri": ISSUER}}, {**body, "aws": {"accountId": "1"}}):
        assert status(providers.create(parent=pool, workloadIdentityPoolProviderId="github", body=wrong))[0] == 400
    made = providers.create(parent=pool, workloadIdentityPoolProviderId="github", body=body).execute()
    assert providers.operations().get(name=made["name"]).execute()["done"]
    provider = made["response"]["name"]
    assert providers.get(name=provider).execute()["state"] == "ACTIVE"
    assert [p["name"] for p in providers.list(parent=pool).execute()["workloadIdentityPoolProviders"]] == [provider]
    assert [p["name"] for p in pools.list(parent=parent).execute()["workloadIdentityPools"]] == [pool]

    audience = f"//iam.googleapis.com/{provider}"
    token = exchange(url, tmp_path, audience, subject_token(audience))
    info = requests.get(f"{url}/tokeninfo", params={"access_token": token}).json()
    assert info["email"] == f"principal://iam.googleapis.com/{pool}/subject/repo:acme/app"
    for refused, why in ((subject_token("elsewhere"), "audience"),
                         (subject_token(audience, iss="https://evil.example.com"), "invalid"),
                         (subject_token(audience, owner="mallory"), "attribute condition"),
                         (subject_token(audience, exp=1), "expired"),
                         (subject_token(audience)[:-6] + "AAAAAA", "signature")):
        with pytest.raises(OAuthError, match=why):
            exchange(url, tmp_path, audience, refused)

    sa = account(url, "wiftarget", project)
    member = f"principal://iam.googleapis.com/{pool}/subject/repo:acme/app"
    bind(url, project, ("roles/iam.serviceAccountUser", member))
    mine = client(url, token).projects().serviceAccounts()
    with enforced(url):
        assert mine.get(name=sa["name"]).execute()
    pools.patch(name=pool, updateMask="disabled", body={"disabled": True}).execute()
    with pytest.raises(OAuthError, match="disabled"):
        exchange(url, tmp_path, audience, subject_token(audience))
    with enforced(url):
        assert status(mine.get(name=sa["name"]))[0] == 403
    pools.patch(name=pool, updateMask="disabled", body={"disabled": False}).execute()
    with enforced(url):
        assert mine.get(name=sa["name"]).execute()

    providers.patch(name=provider, updateMask="attributeCondition",
                    body={"attributeCondition": "assertion.owner == 'other'"}).execute()
    with pytest.raises(OAuthError, match="attribute condition"):
        exchange(url, tmp_path, audience, subject_token(audience))
    assert status(providers.patch(name=provider, updateMask="state", body={"state": "DELETED"}))[0] == 400

    providers.delete(name=provider).execute()
    assert providers.get(name=provider).execute()["state"] == "DELETED"
    assert providers.list(parent=pool).execute().get("workloadIdentityPoolProviders", []) == []
    with pytest.raises(OAuthError, match="deleted"):
        exchange(url, tmp_path, audience, subject_token(audience))
    providers.undelete(name=provider, body={}).execute()
    assert providers.get(name=provider).execute()["state"] == "ACTIVE"

    pools.delete(name=pool).execute()
    gone = pools.get(name=pool).execute()
    assert gone["state"] == "DELETED" and gone["expireTime"]
    assert pools.list(parent=parent).execute().get("workloadIdentityPools", []) == []
    assert len(pools.list(parent=parent, showDeleted=True).execute()["workloadIdentityPools"]) == 1
    assert status(pools.delete(name=pool)) == (400, "FAILED_PRECONDITION")
    pools.undelete(name=pool, body={}).execute()
    assert pools.get(name=pool).execute()["state"] == "ACTIVE"


def test_public_key_data_of_a_generated_key(url):
    sas = client(url).projects().serviceAccounts()
    sa = sas.create(name="projects/p-keys", body={"accountId": "generated-keys"}).execute()
    made = sas.keys().create(name=sa["name"], body={}).execute()
    private = serialization.load_pem_private_key(
        json.loads(base64.b64decode(made["privateKeyData"]))["private_key"].encode(), None)
    numbers = private.public_key().public_numbers()

    keys = sas.keys()
    for kwargs in [{}, {"publicKeyType": "TYPE_NONE"}]:
        assert "publicKeyData" not in keys.get(name=made["name"], **kwargs).execute()
    pem = base64.b64decode(keys.get(name=made["name"], publicKeyType="TYPE_X509_PEM_FILE").execute()["publicKeyData"])
    cert = x509.load_pem_x509_certificate(pem)
    assert cert.public_key().public_numbers() == numbers
    cert.verify_directly_issued_by(cert)
    raw = base64.b64decode(keys.get(name=made["name"], publicKeyType="TYPE_RAW_PUBLIC_KEY").execute()["publicKeyData"])
    assert serialization.load_pem_public_key(raw).public_numbers() == numbers
    assert all("publicKeyData" not in k for k in keys.list(name=sa["name"]).execute()["keys"])
