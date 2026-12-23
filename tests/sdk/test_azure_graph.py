# verifies(L2): azure/graph: applications.create, applications.list, applications.get, applications.update
# verifies(L2): azure/graph: applications.delete, applications.addPassword, applications.removePassword
# verifies(L2): azure/graph: servicePrincipals.create, servicePrincipals.list, servicePrincipals.get
# verifies(L2): azure/graph: servicePrincipals.update, servicePrincipals.delete
# verifies(L2): azure/graph: appRoleAssignments.create, appRoleAssignments.list, appRoleAssignments.delete
# verifies(L2): azure/graph: users.create, users.list, users.get, users.update, users.delete
# verifies(L2): azure/graph: groups.create, groups.list, groups.get, groups.update, groups.delete
# verifies(L2): azure/graph: members.list, members.add, members.remove, me
# verifies(L2): azure/entra: authorize, authorizeSubmit, deviceCode, deviceLogin, deviceLoginSubmit, userinfo
import base64
import hashlib
import json
import urllib.parse
import uuid

import jwt
import msal
import pytest
import requests
from azure.core.exceptions import ClientAuthenticationError
from azure.identity import ClientSecretCredential

from conftest import start

TENANT = "11111111-1111-1111-1111-111111111111"
GRAPH = "https://graph.microsoft.com"
GRAPH_APP = "00000003-0000-0000-c000-000000000000"
REDIRECT = "http://localhost:3000/cb"
PASSWORD = "Sup3r-secret"
APP_READ = "9a5d68dd-52b0-4cc2-bd40-abcf44ac3a30"
USER_WRITE = "741f803b-c850-494e-b5df-cde7c675a1ca"


@pytest.fixture
def https(mcle_https, monkeypatch):
    url, bundle = mcle_https
    monkeypatch.setenv("REQUESTS_CA_BUNDLE", bundle)
    return url


def token(url, client_id="admin-cli", secret="x", scope=f"{GRAPH}/.default", tenant=TENANT, **extra):
    return requests.post(f"{url}/{tenant}/oauth2/v2.0/token", data={
        "grant_type": "client_credentials", "client_id": client_id, "client_secret": secret, "scope": scope, **extra},
        headers={"x-client-sku": "test"})


class Graph:
    def __init__(self, url, bearer=None, headers=None):
        self.url = f"{url}/v1.0"
        self.s = requests.Session()
        self.s.headers.update(headers or {})
        bearer = bearer or token(url).json()["access_token"]
        self.s.headers["Authorization"] = f"Bearer {bearer}"

    def __call__(self, method, path, body=None, status=None, **kw):
        r = self.s.request(method, f"{self.url}/{path}", json=body, **kw)
        expected = status or {"POST": 201, "GET": 200, "PATCH": 204, "DELETE": 204}[method]
        assert r.status_code == expected, (r.status_code, r.text)
        return r.json() if r.content else None


def code_of(r):
    return r.json()["error_codes"][0]


def claims(t):
    body = t.split(".")[1]
    return json.loads(base64.urlsafe_b64decode(body + "=" * (-len(body) % 4)))


def register(g, **app):
    app = g("POST", "applications", {"displayName": "app", **app})
    secret = g("POST", f"applications/{app['id']}/addPassword", {}, status=200)
    return app, secret


def new_user(g, **extra):
    name = f"{uuid.uuid4().hex[:8]}@contoso.example"
    return g("POST", "users", {
        "accountEnabled": True, "displayName": "Ann", "userPrincipalName": name, "mailNickname": "ann", "mail": name,
        "passwordProfile": {"password": PASSWORD, "forceChangePasswordNextSignIn": False}, **extra})


def test_registered_app_secret_is_enforced(https):
    g = Graph(https)
    app, secret = register(g)
    assert secret["secretText"] and secret["hint"] == secret["secretText"][:3]
    stored = g("GET", f"applications/{app['id']}")
    assert stored["passwordCredentials"][0]["secretText"] is None and "_secrets" not in stored
    assert secret["secretText"] not in json.dumps(stored)

    def credential(value, tenant=TENANT):
        return ClientSecretCredential(tenant, app["appId"], value, authority=https, disable_instance_discovery=True)

    assert claims(credential(secret["secretText"]).get_token(f"{GRAPH}/.default").token)["appid"] == app["appId"]
    with pytest.raises(ClientAuthenticationError):
        credential("wrong-secret").get_token(f"{GRAPH}/.default")
    with pytest.raises(ClientAuthenticationError):
        credential(secret["secretText"], "22222222-2222-2222-2222-222222222222").get_token(f"{GRAPH}/.default")
    assert code_of(token(https, app["appId"], "wrong")) == 7000215
    assert code_of(token(https, app["appId"].upper(), "wrong")) == 7000215
    assert code_of(token(https, app["appId"], "", client_assertion="a.b.c")) == 700213
    ok = requests.post(f"{https}/{TENANT}/oauth2/v2.0/token", auth=(app["appId"], secret["secretText"]),
                       data={"grant_type": "client_credentials", "scope": f"{GRAPH}/.default"},
                       headers={"x-client-sku": "test"})
    assert ok.status_code == 200

    expired = g("POST", f"applications/{app['id']}/addPassword", {"passwordCredential": {
        "startDateTime": "2000-01-01T00:00:00Z", "endDateTime": "2001-01-01T00:00:00Z"}}, status=200)
    assert code_of(token(https, app["appId"], expired["secretText"])) == 7000222
    g("POST", f"applications/{app['id']}/removePassword", {"keyId": secret["keyId"]}, status=204)
    assert code_of(token(https, app["appId"], secret["secretText"])) == 7000215
    imds = requests.get(f"{https}/metadata/identity/oauth2/token", headers={"Metadata": "true"},
                        params={"resource": GRAPH, "client_id": app["appId"], "api-version": "2018-02-01"})
    assert imds.status_code == 400
    # An id that is not registered keeps working with any secret.
    assert token(https, "some-unregistered-app", "anything").status_code == 200


def test_applications_principals_and_roles(https):
    g = Graph(https)
    api_uri = f"api://{uuid.uuid4()}"
    role_id = str(uuid.uuid4())
    api, _ = register(g, identifierUris=[api_uri], appRoles=[
        {"id": role_id, "value": "Orders.Read", "displayName": "r", "allowedMemberTypes": ["Application"]}])
    client, secret = register(g, displayName="client")
    for bad in [{"identifierUris": [GRAPH]}, {"web": {"redirectUris": ["javascript://x"]}},
                {"signInAudience": "AzureADMultipleOrgs"}, {"api": {}}, {"identifierUris": [api_uri]}]:
        r = g("POST", "applications", {"displayName": "x", **bad}, status=400)
        assert r["error"]["code"] != ""
    found = g("GET", f"applications?$filter=appId eq '{client['appId']}'&$select=id,displayName")["value"]
    assert found == [{"id": client["id"], "displayName": "client"}]
    first = g("GET", "applications?$top=1")
    assert len(first["value"]) == 1
    assert g.s.get(first["@odata.nextLink"]).json()["value"][0]["id"] != first["value"][0]["id"]
    assert g("GET", "applications?$expand=owners", status=400)["error"]["code"] == "Request_UnsupportedQuery"
    g("PATCH", f"applications/{client['id']}", {"description": "d"})

    resource = g("POST", "servicePrincipals", {"appId": api["appId"]})
    mine = g("POST", "servicePrincipals", {"appId": client["appId"]})
    g("POST", "servicePrincipals", {"appId": client["appId"]}, status=400)
    assert g("GET", f"servicePrincipals/{mine['id']}")["appId"] == client["appId"]
    graph_sp = g("GET", f"servicePrincipals?$filter=appId eq '{GRAPH_APP}'")["value"][0]
    assert "Application.ReadWrite.All" in [r["value"] for r in graph_sp["appRoles"]]

    def assign(resource_id, role, status=201):
        return g("POST", f"servicePrincipals/{mine['id']}/appRoleAssignments",
                 {"principalId": mine["id"], "resourceId": resource_id, "appRoleId": role}, status=status)

    assign(graph_sp["id"], str(uuid.uuid4()), status=400)
    made = assign(resource["id"], role_id)
    assign(resource["id"], role_id, status=400)
    got = token(https, client["appId"], secret["secretText"], scope=f"{api_uri}/.default").json()["access_token"]
    assert claims(got)["roles"] == ["Orders.Read"] and claims(got)["aud"] == api_uri
    listed = g("GET", f"servicePrincipals/{mine['id']}/appRoleAssignments")["value"]
    assert [a["id"] for a in listed] == [made["id"]]
    g("DELETE", f"servicePrincipals/{mine['id']}/appRoleAssignments/{made['id']}")

    g("PATCH", f"servicePrincipals/{mine['id']}", {"accountEnabled": False})
    assert code_of(token(https, client["appId"], secret["secretText"])) == 7000112
    g("DELETE", f"servicePrincipals/{mine['id']}")
    g("DELETE", f"servicePrincipals/{graph_sp['id']}", status=400)
    g("DELETE", f"applications/{client['id']}")
    g("GET", f"applications/{client['id']}", status=404)


def test_graph_needs_a_signed_graph_token(mcle):
    good = token(mcle).json()["access_token"]
    arm = token(mcle, scope="https://management.azure.com/.default").json()["access_token"]
    head, body, _ = good.split(".")
    none = base64.urlsafe_b64encode(b'{"alg":"none"}').rstrip(b"=").decode()
    for bearer in ["", arm, f"{none}.{body}.", f"{head}.{body}.AAAA"]:
        r = requests.get(f"{mcle}/v1.0/applications", headers={"Authorization": f"Bearer {bearer}"})
        assert r.status_code == 401, (bearer[:20], r.text)
    assert requests.get(f"{mcle}/v1.0/applications").status_code == 401


def test_users_and_groups(mcle):
    g = Graph(mcle)
    user = new_user(g)
    assert "password" not in json.dumps(user).lower()
    name = user["userPrincipalName"]
    g("POST", "users", {"accountEnabled": True, "displayName": "d", "userPrincipalName": name.upper(),
                        "mailNickname": "d", "passwordProfile": {"password": PASSWORD}}, status=400)
    g("POST", "users", {"accountEnabled": True, "displayName": "d", "userPrincipalName": "w@x.example",
                        "mailNickname": "d", "passwordProfile": {"password": "password"}}, status=400)
    assert g("GET", f"users/{name}")["id"] == user["id"]
    assert g("GET", f"users?$filter=userPrincipalName eq '{name}'")["value"][0]["id"] == user["id"]
    g("PATCH", f"users/{user['id']}", {"jobTitle": "Dev"})
    group = g("POST", "groups", {"displayName": "devs", "mailNickname": "devs", "mailEnabled": False,
                                 "securityEnabled": True})
    g("POST", "groups", {"displayName": "m", "mailNickname": "m", "mailEnabled": True}, status=400)
    assert group["id"] in [x["id"] for x in g("GET", "groups")["value"]]
    g("PATCH", f"groups/{group['id']}", {"description": "d"})
    assert g("GET", f"groups/{group['id']}")["description"] == "d"
    ref = {"@odata.id": f"{GRAPH}/v1.0/directoryObjects/{user['id']}"}
    g("POST", f"groups/{group['id']}/members/$ref", ref, status=204)
    assert [m["id"] for m in g("GET", f"groups/{group['id']}/members")["value"]] == [user["id"]]
    g("DELETE", f"groups/{group['id']}/members/{user['id']}/$ref")
    assert g("GET", f"groups/{group['id']}/members")["value"] == []
    g("DELETE", f"groups/{group['id']}")
    g("DELETE", f"users/{user['id']}")
    g("GET", f"users/{user['id']}", status=404)


def public_app(g, **extra):
    app = g("POST", "applications", {"displayName": "spa", "publicClient": {"redirectUris": [REDIRECT]},
                                     "isFallbackPublicClient": True, **extra})
    return app


def submit(url, flow_uri, name, password):
    parts = urllib.parse.urlsplit(flow_uri)
    form = dict(urllib.parse.parse_qsl(parts.query))
    return requests.post(f"{url}{parts.path}", data={**form, "username": name, "password": password},
                         allow_redirects=False)


def test_authorization_code_with_pkce(https):
    g = Graph(https)
    app, user = public_app(g), new_user(g)
    name = user["userPrincipalName"]
    client = msal.PublicClientApplication(app["appId"], authority=f"{https}/{TENANT}", instance_discovery=False)
    flow = client.initiate_auth_code_flow(["User.Read"], redirect_uri=REDIRECT)
    page = requests.get(flow["auth_uri"])
    assert page.status_code == 200 and "password" in page.text

    bad = submit(https, flow["auth_uri"], name, "Wrong-passw0rd")
    unknown = submit(https, flow["auth_uri"], "nobody@contoso.example", PASSWORD)
    assert bad.status_code == unknown.status_code == 400 and bad.text == unknown.text

    done = submit(https, flow["auth_uri"], name, PASSWORD)
    assert done.status_code == 302 and done.headers["location"].startswith(REDIRECT + "?")
    answer = dict(urllib.parse.parse_qsl(urllib.parse.urlsplit(done.headers["location"]).query))
    result = client.acquire_token_by_auth_code_flow(flow, answer)
    assert "access_token" in result, result
    assert result["id_token_claims"]["oid"] == user["id"] and result["id_token_claims"]["aud"] == app["appId"]
    bearer = {"Authorization": f"Bearer {result['access_token']}"}
    assert requests.get(f"{https}/oidc/userinfo", headers=bearer).json()["sub"] == user["id"]
    assert requests.get(f"{https}/v1.0/me", headers=bearer).json()["userPrincipalName"] == name
    head, body, _ = result["access_token"].split(".")
    forged = {"Authorization": f"Bearer {head}.{body}.AAAA"}
    assert requests.get(f"{https}/oidc/userinfo", headers=forged).status_code == 401
    keys = jwt.PyJWKSet.from_dict(requests.get(f"{https}/{TENANT}/discovery/v2.0/keys").json())
    jwt.decode(result["id_token"], keys.keys[0].key, algorithms=["RS256"], audience=app["appId"])
    account = client.get_accounts()[0]
    assert client.acquire_token_silent(["User.Read"], account, force_refresh=True)["access_token"]


def test_authorization_is_refused(https):
    g = Graph(https)
    app, user = public_app(g), new_user(g)
    name = user["userPrincipalName"]
    verifier = uuid.uuid4().hex * 2
    challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).decode().rstrip("=")
    authorize = f"{https}/{TENANT}/oauth2/v2.0/authorize"
    query = {"client_id": app["appId"], "response_type": "code", "redirect_uri": REDIRECT, "scope": "openid offline_access",
             "state": "s\"<", "code_challenge": challenge, "code_challenge_method": "S256"}

    for bad in [{"redirect_uri": REDIRECT + "/x"}, {"redirect_uri": "http://localhost:3001/cb"},
                {"client_id": str(uuid.uuid4())}]:
        r = requests.get(authorize, params={**query, **bad}, allow_redirects=False)
        assert r.status_code == 400 and "location" not in r.headers
    for bad in [{"code_challenge_method": "plain"}, {"code_challenge": None, "code_challenge_method": None},
                {"scope": "Mail.Read"}, {"response_type": "token"}]:
        r = requests.get(authorize, params={**query, **bad}, allow_redirects=False)
        assert r.status_code == 302 and "error=" in r.headers["location"], bad
    assert "s&quot;&lt;" in requests.get(authorize, params=query).text

    def code():
        r = requests.post(authorize, data={**query, "username": name, "password": PASSWORD}, allow_redirects=False)
        assert r.status_code == 302, r.text
        return dict(urllib.parse.parse_qsl(urllib.parse.urlsplit(r.headers["location"]).query))["code"]

    def redeem(**form):
        form = {"grant_type": "authorization_code", "client_id": app["appId"], "redirect_uri": REDIRECT,
                "code_verifier": verifier, **form}
        return requests.post(f"{https}/{TENANT}/oauth2/v2.0/token", data=form, headers={"x-client-sku": "t"})

    assert code_of(redeem(code=code(), code_verifier="a" * 64)) == 501481
    assert code_of(redeem(code=code(), redirect_uri=REDIRECT + "x")) == 500112
    assert code_of(redeem(code=code(), client_secret="s")) == 700025
    other = public_app(g)
    assert code_of(redeem(code=code(), client_id=other["appId"])) == 70008
    once = code()
    tokens = redeem(code=once).json()
    assert code_of(redeem(code=once)) == 70008
    assert code_of(redeem(grant_type="refresh_token", refresh_token=tokens["refresh_token"], client_id=other["appId"])) == 70000
    assert code_of(redeem(grant_type="refresh_token", refresh_token=tokens["refresh_token"], scope="User.Read")) == 70011
    g("PATCH", f"users/{user['id']}", {"accountEnabled": False})
    assert code_of(redeem(grant_type="refresh_token", refresh_token=tokens["refresh_token"])) == 50057

    web = g("POST", "applications", {"displayName": "web", "web": {"redirectUris": [REDIRECT]}})
    g("PATCH", f"users/{user['id']}", {"accountEnabled": True})
    query["client_id"] = web["appId"]
    assert code_of(redeem(code=code(), client_id=web["appId"])) == 7000218


def test_device_code(https):
    g = Graph(https)
    app, user = public_app(g), new_user(g)
    client = msal.PublicClientApplication(app["appId"], authority=f"{https}/{TENANT}", instance_discovery=False)
    flow = client.initiate_device_flow(scopes=["User.Read"])
    assert "user_code" in flow, flow

    def poll():
        return requests.post(f"{https}/{TENANT}/oauth2/v2.0/token", headers={"x-client-sku": "t"}, data={
            "grant_type": "urn:ietf:params:oauth:grant-type:device_code", "client_id": app["appId"],
            "device_code": flow["device_code"]})

    assert poll().json()["error"] == "authorization_pending"
    assert requests.get(flow["verification_uri"]).status_code == 200
    wrong = requests.post(flow["verification_uri"], data={
        "user_code": flow["user_code"], "username": user["userPrincipalName"], "password": "nope"})
    assert wrong.status_code == 400 and poll().json()["error"] == "authorization_pending"
    approve = {"user_code": flow["user_code"].lower(), "username": user["userPrincipalName"], "password": PASSWORD}
    assert requests.post(flow["verification_uri"], data=approve).status_code == 200
    result = client.acquire_token_by_device_flow(flow)
    assert "access_token" in result, result
    assert "User.Read" in claims(result["access_token"])["scp"].split()
    assert poll().json()["error"] == "expired_token"
    assert requests.post(flow["verification_uri"], data=approve).status_code == 400

    closed = g("POST", "applications", {"displayName": "no-device"})
    r = requests.post(f"{https}/{TENANT}/oauth2/v2.0/devicecode", data={"client_id": closed["appId"], "scope": "openid"},
                      headers={"x-client-sku": "t"})
    assert r.status_code == 401


def test_sandboxes_are_isolated(sandbox):
    url, box = sandbox
    inside = Graph(url, headers={"x-mcle-sandbox": box["id"]})
    app, secret = register(inside)
    assert Graph(url)("GET", f"applications?$filter=appId eq '{app['appId']}'")["value"] == []
    # The client id says which sandbox a token request belongs to.
    assert code_of(token(url, app["appId"], "wrong")) == 7000215
    assert token(url, app["appId"], secret["secretText"]).status_code == 200


@pytest.fixture(scope="module")
def url():
    yield from start({"MCLE_IAM": "enforce"})


def test_iam_enforce(url):
    def mode(value):
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": value}).raise_for_status()

    # Nothing is granted yet, so the sandbox's Graph is not modelled: the bootstrap works.
    admin = Graph(url)
    app, secret = register(admin)
    mine = admin("POST", "servicePrincipals", {"appId": app["appId"]})
    admin("POST", f"servicePrincipals/{mine['id']}/appRoleAssignments",
          {"principalId": mine["id"], "resourceId": admin(
              "GET", f"servicePrincipals?$filter=appId eq '{GRAPH_APP}'")["value"][0]["id"], "appRoleId": APP_READ})
    # From here on only what is granted is allowed.
    got = token(url, app["appId"], secret["secretText"]).json()["access_token"]
    assert claims(got)["roles"] == ["Application.Read.All"]
    reader = Graph(url, got)
    reader("GET", "applications")
    reader("GET", f"applications/{app['id']}")
    denied = reader("POST", "applications", {"displayName": "no"}, status=403)
    assert denied["error"]["code"] != ""
    reader("GET", "users", status=403)
    reader("POST", f"servicePrincipals/{mine['id']}/appRoleAssignments",
           {"principalId": mine["id"], "resourceId": "x", "appRoleId": USER_WRITE}, status=403)
    Graph(url, token(url, "stranger").json()["access_token"])("GET", "applications", status=403)
    admin("GET", "applications", status=403)

    # A grant takes effect, and goes away, without a new token.
    mode("audit")
    graph_id = admin("GET", f"servicePrincipals?$filter=appId eq '{GRAPH_APP}'")["value"][0]["id"]
    grant = admin("POST", f"servicePrincipals/{mine['id']}/appRoleAssignments",
                  {"principalId": mine["id"], "resourceId": graph_id, "appRoleId": USER_WRITE})
    mode("enforce")
    user = new_user(reader)
    reader("GET", f"users/{user['id']}")
    mode("audit")
    admin("DELETE", f"servicePrincipals/{mine['id']}/appRoleAssignments/{grant['id']}")
    mode("enforce")
    reader("GET", "users", status=403)
    mode("audit")


def test_a_registered_app_is_registered_in_every_sandbox(sandbox):
    url, box = sandbox
    app, secret = register(Graph(url))
    appid = app["appId"]
    elsewhere = {"x-mcle-sandbox": box["id"], "x-client-sku": "t"}
    grant = {"grant_type": "client_credentials", "client_secret": "anything"}
    imds = {"resource": GRAPH, "api-version": "2018-02-01"}
    attempts = []
    for client_id in [appid, appid.upper()]:
        v2 = {**grant, "client_id": client_id, "scope": f"{GRAPH}/.default"}
        attempts += [
            ("v2", requests.post(f"{url}/{TENANT}/oauth2/v2.0/token", data=v2, headers=elsewhere)),
            ("v1", requests.post(f"{url}/{TENANT}/oauth2/token", headers=elsewhere,
                                 data={**grant, "client_id": client_id, "resource": GRAPH})),
            ("basic", requests.post(f"{url}/{TENANT}/oauth2/v2.0/token", auth=(client_id, "anything"), headers=elsewhere,
                                    data={"grant_type": "client_credentials", "scope": f"{GRAPH}/.default"})),
            ("refresh", requests.post(f"{url}/{TENANT}/oauth2/v2.0/token", headers=elsewhere, data={
                "grant_type": "refresh_token", "refresh_token": "made-up", "client_id": client_id,
                "scope": f"{GRAPH}/.default"})),
            ("imds", requests.get(f"{url}/metadata/identity/oauth2/token", params={**imds, "client_id": client_id},
                                  headers={"Metadata": "true", **elsewhere})),
            ("msi", requests.get(f"{url}/msi/token", params={**imds, "client_id": client_id},
                                 headers={"x-identity-header": "h", **elsewhere})),
        ]
    served = [(how, r.status_code) for how, r in attempts if "access_token" in r.text]
    assert served == []
    # A token issued for the app in its own sandbox is not one of another sandbox.
    good = token(url, appid, secret["secretText"]).json()["access_token"]
    r = requests.get(f"{url}/v1.0/applications", headers={"Authorization": f"Bearer {good}", **elsewhere})
    assert r.status_code == 401, r.text
