# verifies(L2): gcp/identitytoolkit: accounts.signUp, accounts.signInWithPassword, accounts.lookup, accounts.update
# verifies(L2): gcp/identitytoolkit: accounts.delete, accounts.sendOobCode, accounts.resetPassword, token, jwks
# verifies(L2): gcp/identitytoolkit: projects.accounts, projects.accounts.lookup, projects.accounts.update
# verifies(L2): gcp/identitytoolkit: projects.accounts.delete, projects.accounts.batchGet, projects.accounts.batchDelete
# verifies(L2): gcp/identitytoolkit: projects.accounts.sendOobCode, emulatorClearAccounts, emulatorOobCodes
import base64
import json
import re
import urllib.parse
import uuid

import jwt
import pytest
import requests
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import iam_v2
from google.oauth2.credentials import Credentials
from googleapiclient.discovery import build
from googleapiclient.errors import HttpError

from conftest import start

PROJECT = "mcle-project"
PASSWORD = "secret-pw1"


def toolkit(url, token=None, key="fake-api-key"):
    kw = {"credentials": Credentials(token)} if token else {"developerKey": key}
    return build("identitytoolkit", "v1", client_options={"api_endpoint": url}, static_discovery=True, **kw)


def error(request):
    with pytest.raises(HttpError) as e:
        request.execute()
    return json.loads(e.value.content)["error"]["message"]


def address():
    return f"{uuid.uuid4().hex[:10]}@example.com"


def claims(url, token, project=PROJECT):
    keys = jwt.PyJWKSet.from_dict(
        requests.get(f"{url}/service_accounts/v1/jwk/securetoken@system.gserviceaccount.com").json())
    return jwt.decode(token, keys[jwt.get_unverified_header(token)["kid"]].key, algorithms=["RS256"],
                      audience=project, issuer=f"https://securetoken.google.com/{project}")


class Created:
    """`projects.accounts` is both a method and a collection; the Python client keeps only the latter."""

    def __init__(self, url, project, body, token="owner"):
        self.r = requests.post(f"{url}/v1/projects/{project}/accounts", json=body,
                               headers={"Authorization": f"Bearer {token}"})

    def execute(self):
        if self.r.status_code >= 400:
            raise HttpError(type("R", (), {"status": self.r.status_code, "reason": ""}), self.r.content)
        return self.r.json()


def link_code(url, to, headers=None):
    rows = requests.get(f"{url}/_mcle/mailbox", headers=headers or {}).json()
    text = [r for r in rows if to in r["to"]][-1]["text"]
    link = re.search(r"https://\S+", text).group(0)
    return urllib.parse.parse_qs(urllib.parse.urlsplit(link).query)["oobCode"][0]


def refresh(url, token, key="fake-api-key"):
    return requests.post(f"{url}/securetoken.googleapis.com/v1/token", params={"key": key},
                         data={"grant_type": "refresh_token", "refresh_token": token})


def test_client_accounts(mcle):
    accounts = toolkit(mcle).accounts()
    email = address()
    assert error(accounts.signUp(body={"email": email, "password": "123"})).startswith("WEAK_PASSWORD")
    assert error(accounts.signUp(body={"email": "nope", "password": PASSWORD})) == "INVALID_EMAIL"
    made = accounts.signUp(body={"email": email, "password": PASSWORD}).execute()
    assert error(accounts.signUp(body={"email": email.upper(), "password": PASSWORD})) == "EMAIL_EXISTS"
    assert error(accounts.signUp(body={"localId": "x"})).startswith("OPERATION_NOT_ALLOWED")

    who = claims(mcle, made["idToken"])
    assert (who["sub"], who["email"], who["firebase"]["sign_in_provider"]) == (made["localId"], email, "password")
    with pytest.raises(jwt.InvalidTokenError):
        claims(mcle, made["idToken"], "other")

    bad = [{"email": email, "password": "wrong-password"}, {"email": address(), "password": PASSWORD}]
    assert {error(accounts.signInWithPassword(body=b)) for b in bad} == {"INVALID_LOGIN_CREDENTIALS"}
    signed = accounts.signInWithPassword(body={"email": email, "password": PASSWORD}).execute()
    token = signed["idToken"]
    assert accounts.lookup(body={"idToken": token}).execute()["users"][0]["email"] == email
    head, body, sig = token.split(".")
    for forged in [f"eyJhbGciOiJub25lIn0.{body}.", f"{head}.{body}.{'B' if sig[0] == 'A' else 'A'}{sig[1:]}"]:
        assert error(accounts.lookup(body={"idToken": forged})) == "INVALID_ID_TOKEN"

    named = accounts.update(body={"idToken": token, "displayName": "Ann"}).execute()
    assert named["displayName"] == "Ann"
    changed = accounts.update(body={"idToken": token, "password": PASSWORD + "2"}).execute()
    assert claims(mcle, changed["idToken"])["name"] == "Ann"
    # A password change ends earlier refresh tokens.
    assert refresh(mcle, signed["refreshToken"]).json()["error"]["message"] == "INVALID_REFRESH_TOKEN"
    renewed = refresh(mcle, changed["refreshToken"]).json()
    assert claims(mcle, renewed["id_token"])["sub"] == made["localId"] and renewed["project_id"] == PROJECT
    assert refresh(mcle, "nonsense").status_code == 400

    anonymous = accounts.signUp(body={}).execute()
    assert claims(mcle, anonymous["idToken"])["firebase"]["sign_in_provider"] == "anonymous"
    accounts.delete(body={"idToken": anonymous["idToken"]}).execute()
    assert error(accounts.lookup(body={"idToken": anonymous["idToken"]})) == "USER_NOT_FOUND"


def test_out_of_band_codes(mcle):
    accounts = toolkit(mcle).accounts()
    email = address()
    made = accounts.signUp(body={"email": email, "password": PASSWORD}).execute()
    assert error(accounts.sendOobCode(body={"requestType": "PASSWORD_RESET", "email": email,
                                            "returnOobLink": True})).startswith("OPERATION_NOT_ALLOWED")
    nobody = address()
    assert accounts.sendOobCode(body={"requestType": "PASSWORD_RESET", "email": nobody}).execute()["email"] == nobody

    accounts.sendOobCode(body={"requestType": "VERIFY_EMAIL", "idToken": made["idToken"]}).execute()
    code = link_code(mcle, email)
    assert error(accounts.resetPassword(body={"oobCode": code, "newPassword": PASSWORD})) == "INVALID_OOB_CODE"
    accounts.update(body={"oobCode": code}).execute()
    assert error(accounts.update(body={"oobCode": code})) == "INVALID_OOB_CODE"
    assert accounts.lookup(body={"idToken": made["idToken"]}).execute()["users"][0]["emailVerified"] is True

    accounts.sendOobCode(body={"requestType": "PASSWORD_RESET", "email": email}).execute()
    code = link_code(mcle, email)
    assert accounts.resetPassword(body={"oobCode": code}).execute()["email"] == email
    assert error(accounts.resetPassword(body={"oobCode": code, "newPassword": "1"})).startswith("WEAK_PASSWORD")
    accounts.resetPassword(body={"oobCode": code, "newPassword": "brand-new-pw"}).execute()
    assert error(accounts.resetPassword(body={"oobCode": code, "newPassword": "brand-new-pw"})) == "INVALID_OOB_CODE"
    assert accounts.signInWithPassword(body={"email": email, "password": "brand-new-pw"}).execute()


def test_admin_and_emulator(mcle):
    admin = toolkit(mcle, token="owner").projects()
    project = "admin-demo"
    rest = f"{mcle}/identitytoolkit.googleapis.com/v1"
    email = address()
    uid = Created(mcle, project, {"localId": "u1", "email": email, "password": PASSWORD}).execute()["localId"]
    Created(mcle, project, {"localId": "u2"}).execute()
    assert error(Created(mcle, project, {"localId": "u1"})) == "DUPLICATE_LOCAL_ID"
    users = admin.accounts()
    assert users.lookup(targetProjectId=project, body={"email": [email]}).execute()["users"][0]["localId"] == uid
    assert users.lookup(targetProjectId="someone-else", body={"localId": [uid]}).execute() == {}
    # Account ids are case-sensitive; email addresses are not.
    assert users.lookup(targetProjectId=project, body={"localId": [uid.upper()]}).execute() == {}
    assert users.lookup(targetProjectId=project, body={"email": [email.upper()]}).execute()["users"]

    claims_json = json.dumps({"role": "editor"})
    users.update(targetProjectId=project, body={"localId": uid, "customAttributes": claims_json}).execute()
    assert error(users.update(targetProjectId=project,
                              body={"localId": uid, "customAttributes": '{"sub": "x"}'})) == "FORBIDDEN_CLAIM"
    signed = requests.post(f"{rest}/accounts:signInWithPassword", params={"key": "k"},
                           json={"email": email, "password": PASSWORD, "targetProjectId": project}).json()
    assert claims(mcle, signed["idToken"], project)["role"] == "editor"
    # A token of one project is refused by another.
    r = requests.post(f"{rest}/accounts:lookup", json={"idToken": signed["idToken"]})
    assert r.json()["error"]["message"] == "INVALID_ID_TOKEN"

    link = users.sendOobCode(targetProjectId=project, body={
        "requestType": "PASSWORD_RESET", "email": email, "returnOobLink": True}).execute()["oobLink"]
    codes = requests.get(f"{mcle}/emulator/v1/projects/{project}/oobCodes").json()["oobCodes"]
    assert [c["oobLink"] for c in codes] == [link]

    first = users.batchGet(targetProjectId=project, maxResults=1).execute()
    assert first["users"][0]["localId"] == "u1"
    second = users.batchGet(targetProjectId=project, maxResults=1, nextPageToken=first["nextPageToken"]).execute()
    assert second["users"][0]["localId"] == "u2" and "nextPageToken" not in second

    for since in [4102444800, "4102444800"]:
        requests.post(f"{rest}/projects/{project}/accounts:update", headers={"Authorization": "Bearer owner"},
                      json={"localId": uid, "validSince": since}).raise_for_status()
        r = requests.post(f"{rest}/accounts:lookup", json={"idToken": signed["idToken"], "targetProjectId": project})
        assert r.json()["error"]["message"] == "TOKEN_EXPIRED"
        assert refresh(mcle, signed["refreshToken"].strip()).status_code == 400
    r = requests.post(f"{rest}/projects/{project}/accounts:update", headers={"Authorization": "Bearer owner"},
                      json={"localId": uid, "disableUser": "yes"})
    assert r.json()["error"]["message"] == "INVALID_ARGUMENT"
    users.update(targetProjectId=project, body={"localId": uid, "disableUser": True}).execute()
    r = requests.post(f"{rest}/accounts:signInWithPassword",
                      json={"email": email, "password": PASSWORD, "targetProjectId": project})
    assert r.json()["error"]["message"] == "USER_DISABLED"
    refused = users.batchDelete(targetProjectId=project, body={"localIds": ["u2"]}).execute()["errors"]
    assert refused[0]["localId"] == "u2"
    users.batchDelete(targetProjectId=project, body={"localIds": ["u2"], "force": True}).execute()
    users.delete(targetProjectId=project, body={"localId": uid}).execute()
    assert error(users.delete(targetProjectId=project, body={"localId": uid})) == "USER_NOT_FOUND"
    Created(mcle, project, {"localId": "u3"}).execute()
    assert requests.delete(f"{mcle}/emulator/v1/projects/{project}/accounts").status_code == 200
    assert users.batchGet(targetProjectId=project).execute()["users"] == []


def test_sandboxes_are_isolated(sandbox):
    url, box = sandbox
    email = address()
    keyed = toolkit(url, key=box["access_key"]).accounts()
    made = keyed.signUp(body={"email": email, "password": PASSWORD}).execute()
    assert error(toolkit(url).accounts().signInWithPassword(
        body={"email": email, "password": PASSWORD})) == "INVALID_LOGIN_CREDENTIALS"
    assert error(toolkit(url).accounts().lookup(body={"idToken": made["idToken"]})) == "INVALID_ID_TOKEN"
    assert keyed.lookup(body={"idToken": made["idToken"]}).execute()["users"]
    assert refresh(url, made["refreshToken"]).status_code == 400


@pytest.fixture(scope="module")
def url():
    yield from start({"MCLE_IAM": "enforce"})


def token(url, email):
    assertion = "e30." + base64.urlsafe_b64encode(json.dumps({
        "iss": email, "scope": "https://www.googleapis.com/auth/cloud-platform",
        "aud": f"{url}/token"}).encode()).rstrip(b"=").decode() + ".sig"
    return requests.post(f"{url}/token", data={
        "grant_type": "urn:ietf:params:oauth:grant-type:jwt-bearer", "assertion": assertion}).json()["access_token"]


def test_iam_enforce(url):
    # Sign-up needs no permission.
    accounts = toolkit(url).accounts()
    uid = accounts.signUp(body={"email": address(), "password": PASSWORD}).execute()["localId"]
    here, there = "idp-here", "idp-there"
    admin = "admin@idp-here.iam.gserviceaccount.com"
    nobody = token(url, "nobody@idp-here.iam.gserviceaccount.com")
    held = token(url, admin)

    def mode(value):
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": value})

    mode("audit")
    requests.post(f"{url}/v1/projects/{here}:setIamPolicy", json={
        "policy": {"bindings": [{"role": "roles/editor", "members": [f"serviceAccount:{admin}"]}]}}).raise_for_status()
    Created(url, here, {"localId": "a"}).execute()
    mode("enforce")

    def refused(request):
        with pytest.raises(HttpError) as e:
            request.execute()
        assert e.value.resp.status == 403

    users = toolkit(url, token=held).projects().accounts()
    users.lookup(targetProjectId=here, body={"localId": ["a"]}).execute()
    Created(url, here, {"localId": "b"}, held).execute()
    refused(users.lookup(targetProjectId=there, body={"localId": ["a"]}))
    refused(Created(url, there, {"localId": "b"}, held))
    stranger = toolkit(url, token=nobody).projects().accounts()
    refused(stranger.lookup(targetProjectId=here, body={"localId": ["a"]}))
    refused(stranger.delete(targetProjectId=here, body={"localId": "a"}))
    refused(Created(url, here, {}, nobody))
    assert requests.delete(f"{url}/emulator/v1/projects/{here}/accounts",
                           headers={"Authorization": f"Bearer {nobody}"}).status_code == 403

    # An explicit deny wins over the grant.
    mode("audit")
    rule = iam_v2.DenyRule(
        denied_principals=[f"principal://iam.googleapis.com/projects/-/serviceAccounts/{admin}"],
        denied_permissions=["firebaseauth.googleapis.com/users.delete"])
    iam_v2.PoliciesClient(transport="rest", credentials=AnonymousCredentials(),
                          client_options=ClientOptions(api_endpoint=url)).create_policy(request={
        "parent": f"policies/cloudresourcemanager.googleapis.com%2Fprojects%2F{here}/denypolicies",
        "policy_id": "keep-users", "policy": {"rules": [{"deny_rule": rule}]}}).result()
    mode("enforce")
    refused(users.delete(targetProjectId=here, body={"localId": "a"}))
    users.lookup(targetProjectId=here, body={"localId": ["a"]}).execute()
    mode("audit")
    assert uid


def test_codes_and_tokens_stay_in_their_sandbox(sandbox):
    url, box = sandbox
    there = {"x-mcle-sandbox": box["id"]}
    email = address()
    rest = f"{url}/identitytoolkit.googleapis.com/v1"
    made = requests.post(f"{rest}/accounts:signUp", json={"email": email, "password": PASSWORD}).json()
    requests.post(f"{rest}/accounts:sendOobCode", json={"requestType": "PASSWORD_RESET", "email": email})
    code = link_code(url, email)
    for path, body in [("accounts:lookup", {"idToken": made["idToken"]}),
                       ("accounts:resetPassword", {"oobCode": code, "newPassword": "another-pw"}),
                       ("accounts:signInWithPassword", {"email": email, "password": PASSWORD})]:
        assert requests.post(f"{rest}/{path}", json=body, headers=there).status_code == 400, path
    r = requests.post(f"{url}/securetoken.googleapis.com/v1/token", headers=there,
                      data={"grant_type": "refresh_token", "refresh_token": made["refreshToken"]})
    assert r.status_code == 400
