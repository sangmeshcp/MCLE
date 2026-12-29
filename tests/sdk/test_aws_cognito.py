# verifies(L2): aws/cognitoidp: CreateUserPool, DescribeUserPool, UpdateUserPool, DeleteUserPool, ListUserPools
# verifies(L2): aws/cognitoidp: CreateUserPoolClient, DescribeUserPoolClient, UpdateUserPoolClient, DeleteUserPoolClient, ListUserPoolClients
# verifies(L2): aws/cognitoidp: CreateUserPoolDomain, DescribeUserPoolDomain, DeleteUserPoolDomain, SetUserPoolMfaConfig, GetUserPoolMfaConfig
# verifies(L2): aws/cognitoidp: CreateResourceServer, DescribeResourceServer, UpdateResourceServer, DeleteResourceServer, ListResourceServers
# verifies(L2): aws/cognitoidp: CreateGroup, GetGroup, UpdateGroup, DeleteGroup, ListGroups, ListUsersInGroup
# verifies(L2): aws/cognitoidp: AdminAddUserToGroup, AdminRemoveUserFromGroup, AdminListGroupsForUser, AdminCreateUser, AdminGetUser
# verifies(L2): aws/cognitoidp: AdminDeleteUser, AdminSetUserPassword, AdminConfirmSignUp, AdminEnableUser, AdminDisableUser, AdminResetUserPassword
# verifies(L2): aws/cognitoidp: AdminUpdateUserAttributes, AdminDeleteUserAttributes, AdminUserGlobalSignOut, AdminInitiateAuth
# verifies(L2): aws/cognitoidp: AdminRespondToAuthChallenge, AdminSetUserMFAPreference, ListUsers
# verifies(L2): aws/cognitoidp: SignUp, ConfirmSignUp, ResendConfirmationCode, ForgotPassword, ConfirmForgotPassword, InitiateAuth
# verifies(L2): aws/cognitoidp: RespondToAuthChallenge, RevokeToken, GetUser, ChangePassword, UpdateUserAttributes, DeleteUser, GlobalSignOut
# verifies(L2): aws/cognitoidp: AssociateSoftwareToken, VerifySoftwareToken, SetUserMFAPreference
# verifies(L2): aws/cognitoidp: Jwks, OpenidConfiguration, Authorize, Token, UserInfo, Revoke, LoginPage, Login, Logout
# verifies(L2): aws/cognitoidentity: CreateIdentityPool, DescribeIdentityPool, UpdateIdentityPool, DeleteIdentityPool, ListIdentityPools
# verifies(L2): aws/cognitoidentity: SetIdentityPoolRoles, GetIdentityPoolRoles, GetId, GetCredentialsForIdentity
import base64
import hashlib
import hmac
import json
import os
import re
import struct
import time
import urllib.parse
import urllib.request
import uuid

import boto3
import jwt
import pytest
import requests
from botocore.config import Config
from botocore.exceptions import ClientError

from conftest import start
from test_aws_apigatewayv2 import ECHO, allow, function, lambda_route, make_api
from test_aws_iam_resources import ACCOUNT, REGION, arn, user

PASSWORD = "Passw0rd!x"
CALLBACK = "http://localhost:3000/cb"


def client(url, service="cognito-idp", headers=None, **creds):
    creds = creds or {"aws_access_key_id": "test", "aws_secret_access_key": "test"}
    c = boto3.client(service, endpoint_url=url, region_name=REGION,
                     config=Config(retries={"max_attempts": 1}), **creds)
    if headers:
        c.meta.events.register("before-send", lambda request, **_: request.headers.update(headers))
    return c


@pytest.fixture(scope="module")
def idp(mcle):
    return client(mcle)


def error(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def mailbox(url, to, headers=None):
    req = urllib.request.Request(f"{url}/_mcle/mailbox", headers=headers or {})
    rows = json.load(urllib.request.urlopen(req))
    return [r for r in rows if to in r["to"]]


def code_for(url, to, headers=None):
    text = mailbox(url, to, headers)[-1]["text"]
    return re.search(r"code is (\d{6})", text).group(1)


def address():
    return f"{uuid.uuid4().hex[:10]}@example.com"


def make_pool(idp, flows=("ALLOW_USER_PASSWORD_AUTH", "ALLOW_USER_SRP_AUTH", "ALLOW_REFRESH_TOKEN_AUTH",
                          "ALLOW_ADMIN_USER_PASSWORD_AUTH"), pool=None, **client_args):
    pool_id = idp.create_user_pool(PoolName="p", AutoVerifiedAttributes=["email"], **(pool or {}))["UserPool"]["Id"]
    c = idp.create_user_pool_client(UserPoolId=pool_id, ClientName="c", ExplicitAuthFlows=list(flows),
                                    **client_args)["UserPoolClient"]
    return pool_id, c


def confirmed_user(idp, pool_id, name=None, email=None):
    name = name or f"u{uuid.uuid4().hex[:8]}"
    idp.admin_create_user(UserPoolId=pool_id, Username=name, MessageAction="SUPPRESS", UserAttributes=[
        {"Name": "email", "Value": email or address()}, {"Name": "email_verified", "Value": "true"}])
    idp.admin_set_user_password(UserPoolId=pool_id, Username=name, Password=PASSWORD, Permanent=True)
    return name


def sign_in(idp, c, name, password=PASSWORD, **extra):
    return idp.initiate_auth(ClientId=c["ClientId"], AuthFlow="USER_PASSWORD_AUTH",
                             AuthParameters={"USERNAME": name, "PASSWORD": password, **extra})


def verify(url, pool_id, token, **kw):
    doc = requests.get(f"{url}/{pool_id}/.well-known/openid-configuration").json()
    keys = jwt.PyJWKSet.from_dict(requests.get(doc["jwks_uri"]).json())
    key = keys[jwt.get_unverified_header(token)["kid"]].key
    return jwt.decode(token, key, algorithms=["RS256"], issuer=doc["issuer"], **kw)


def test_sign_up_confirm_sign_in_and_tokens(mcle, idp):
    pool_id, c = make_pool(idp)
    email = address()
    attributes = [{"Name": "email", "Value": email}]
    assert error(idp.sign_up, ClientId=c["ClientId"], Username="ann", Password="weak",
                 UserAttributes=attributes) == "InvalidPasswordException"
    assert error(idp.sign_up, ClientId=c["ClientId"], Username="ann", Password=PASSWORD,
                 UserAttributes=[*attributes, {"Name": "email_verified", "Value": "true"}]) == "NotAuthorizedException"
    r = idp.sign_up(ClientId=c["ClientId"], Username="ann", Password=PASSWORD, UserAttributes=attributes)
    assert r["UserConfirmed"] is False and r["CodeDeliveryDetails"]["DeliveryMedium"] == "EMAIL"
    assert error(idp.sign_up, ClientId=c["ClientId"], Username="ann", Password=PASSWORD) == "UsernameExistsException"
    assert error(sign_in, idp=idp, c=c, name="ann") == "UserNotConfirmedException"
    assert error(sign_in, idp=idp, c=c, name="ann", password="Wrong-Passw0rd") == "NotAuthorizedException"

    code = code_for(mcle, email)
    wrong = "000000" if code != "000000" else "111111"
    assert error(idp.confirm_sign_up, ClientId=c["ClientId"], Username="ann",
                 ConfirmationCode=wrong) == "CodeMismatchException"
    idp.confirm_sign_up(ClientId=c["ClientId"], Username="ann", ConfirmationCode=code)
    assert error(idp.confirm_sign_up, ClientId=c["ClientId"], Username="ann",
                 ConfirmationCode=code) == "NotAuthorizedException"

    tokens = sign_in(idp, c, "ann")["AuthenticationResult"]
    claims = verify(mcle, pool_id, tokens["IdToken"], audience=c["ClientId"])
    assert (claims["token_use"], claims["email"], claims["email_verified"], claims["cognito:username"]) == \
        ("id", email, True, "ann")
    access = verify(mcle, pool_id, tokens["AccessToken"])
    assert (access["token_use"], access["client_id"], access["sub"]) == ("access", c["ClientId"], r["UserSub"])
    with pytest.raises(jwt.InvalidAudienceError):
        verify(mcle, pool_id, tokens["IdToken"], audience="other")

    assert idp.get_user(AccessToken=tokens["AccessToken"])["Username"] == "ann"
    assert error(idp.get_user, AccessToken=tokens["IdToken"]) == "NotAuthorizedException"
    head, body, sig = tokens["AccessToken"].split(".")
    none = base64.urlsafe_b64encode(b'{"alg":"none"}').decode().rstrip("=")
    for forged in [f"{none}.{body}.", f"{head}.{body}.{'B' if sig[0] == 'A' else 'A'}{sig[1:]}"]:
        assert error(idp.get_user, AccessToken=forged) == "NotAuthorizedException"

    idp.update_user_attributes(AccessToken=tokens["AccessToken"], UserAttributes=[{"Name": "name", "Value": "Ann"}])
    assert error(idp.change_password, AccessToken=tokens["AccessToken"], PreviousPassword="nope",
                 ProposedPassword=PASSWORD) == "NotAuthorizedException"
    idp.change_password(AccessToken=tokens["AccessToken"], PreviousPassword=PASSWORD, ProposedPassword=PASSWORD + "2")

    def refresh(token):
        return idp.initiate_auth(ClientId=c["ClientId"], AuthFlow="REFRESH_TOKEN_AUTH",
                                 AuthParameters={"REFRESH_TOKEN": token})["AuthenticationResult"]

    renewed = refresh(tokens["RefreshToken"])
    assert "RefreshToken" not in renewed
    assert verify(mcle, pool_id, renewed["IdToken"], audience=c["ClientId"])["name"] == "Ann"
    idp.revoke_token(ClientId=c["ClientId"], Token=tokens["RefreshToken"])
    assert error(refresh, token=tokens["RefreshToken"]) == "NotAuthorizedException"
    assert error(idp.get_user, AccessToken=renewed["AccessToken"]) == "NotAuthorizedException"

    second = sign_in(idp, c, "ann", PASSWORD + "2")["AuthenticationResult"]
    idp.global_sign_out(AccessToken=second["AccessToken"])
    assert error(refresh, token=second["RefreshToken"]) == "NotAuthorizedException"
    assert error(idp.get_user, AccessToken=second["AccessToken"]) == "NotAuthorizedException"
    third = sign_in(idp, c, "ann", PASSWORD + "2")["AuthenticationResult"]
    idp.delete_user(AccessToken=third["AccessToken"])
    assert error(sign_in, idp=idp, c=c, name="ann") == "UserNotFoundException"


# The client half of Cognito's SRP, as the Amplify libraries compute it.
N = int("""FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74020BBEA63B139B22514A08798E3404DD
EF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED
EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3DC2007CB8A163BF0598DA48361C55D39A69163FA8FD24CF5F
83655D23DCA3AD961C62F356208552BB9ED529077096966D670C354E4ABC9804F1746C08CA18217C32905E462E36CE3B
E39E772C180E86039B2783A2EC07A28FB5C55DF06F4C52C9DE2BCBF6955817183995497CEA956AE515D2261898FA0510
15728E5A8AAAC42DAD33170D04507A33A85521ABDF1CBA64ECFB850458DBEF0A8AEA71575D060C7DB3970F85A6E1E4C7
ABF5AE8CDB0933D71E8C94E04A25619DCEE3D2261AD2EE6BF12FFA06D98A0864D87602733EC86A64521F2B18177B200C
BBE117577A615D6C770988C0BAD946E208E24FA074E5AB3143DB5BFCE0FD108E4B82D120A93AD2CAFFFFFFFFFFFFFFFF
""".replace("\n", ""), 16)


def pad(n):
    b = n.to_bytes((n.bit_length() + 7) // 8 or 1, "big")
    return b"\0" + b if b[0] & 0x80 else b


def H(*parts):
    return hashlib.sha256(b"".join(parts)).digest()


def srp_sign_in(idp, pool_id, c, name, password):
    a = int.from_bytes(os.urandom(128), "big")
    A = pow(2, a, N)
    r = idp.initiate_auth(ClientId=c["ClientId"], AuthFlow="USER_SRP_AUTH",
                          AuthParameters={"USERNAME": name, "SRP_A": f"{A:x}"})
    p = r["ChallengeParameters"]
    B, salt, user_id = int(p["SRP_B"], 16), int(p["SALT"], 16), p["USER_ID_FOR_SRP"]
    pool_name = pool_id.split("_", 1)[1]
    u = int.from_bytes(H(pad(A), pad(B)), "big")
    x = int.from_bytes(H(pad(salt), H(f"{pool_name}{user_id}:{password}".encode())), "big")
    k = int.from_bytes(H(pad(N), pad(2)), "big")
    S = pow((B - k * pow(2, x, N)) % N, a + u * x, N)
    prk = hmac.new(pad(u), pad(S), hashlib.sha256).digest()
    key = hmac.new(prk, b"Caldera Derived Key\x01", hashlib.sha256).digest()[:16]
    stamp = "Mon Jan 5 10:00:00 UTC 2026"
    block = base64.b64decode(p["SECRET_BLOCK"])
    sig = hmac.new(key, pool_name.encode() + user_id.encode() + block + stamp.encode(), hashlib.sha256).digest()
    answer = dict(ClientId=c["ClientId"], ChallengeName="PASSWORD_VERIFIER", ChallengeResponses={
        "USERNAME": p["USERNAME"], "PASSWORD_CLAIM_SECRET_BLOCK": p["SECRET_BLOCK"],
        "PASSWORD_CLAIM_SIGNATURE": base64.b64encode(sig).decode(), "TIMESTAMP": stamp})
    return answer


def test_srp(mcle, idp):
    pool_id, c = make_pool(idp)
    name = confirmed_user(idp, pool_id)
    answer = srp_sign_in(idp, pool_id, c, name, PASSWORD)
    tokens = idp.respond_to_auth_challenge(**answer)["AuthenticationResult"]
    assert verify(mcle, pool_id, tokens["IdToken"], audience=c["ClientId"])["cognito:username"] == name
    assert error(idp.respond_to_auth_challenge, **answer) == "NotAuthorizedException"
    assert error(idp.respond_to_auth_challenge,
                 **srp_sign_in(idp, pool_id, c, name, "Wrong-Passw0rd")) == "NotAuthorizedException"
    for bad in ["0", f"{N:x}", f"{2 * N:x}"]:
        assert error(idp.initiate_auth, ClientId=c["ClientId"], AuthFlow="USER_SRP_AUTH",
                     AuthParameters={"USERNAME": name, "SRP_A": bad}) == "InvalidParameterException"


def test_generated_temporary_password_meets_a_long_minimum(idp):
    pool_id, _ = make_pool(idp, pool={"Policies": {"PasswordPolicy": {"MinimumLength": 99}}})
    user = idp.admin_create_user(UserPoolId=pool_id, Username="long", MessageAction="SUPPRESS")["User"]
    assert user["UserStatus"] == "FORCE_CHANGE_PASSWORD"


def test_hidden_users_look_like_wrong_passwords(idp):
    pool_id, c = make_pool(idp, PreventUserExistenceErrors="ENABLED")
    assert error(sign_in, idp=idp, c=c, name="nobody") == "NotAuthorizedException"
    assert error(idp.respond_to_auth_challenge,
                 **srp_sign_in(idp, pool_id, c, "nobody", PASSWORD)) == "NotAuthorizedException"
    salts = {idp.initiate_auth(ClientId=c["ClientId"], AuthFlow="USER_SRP_AUTH",
                               AuthParameters={"USERNAME": "nobody", "SRP_A": "1234"})["ChallengeParameters"]["SALT"]
             for _ in range(2)}
    assert len(salts) == 1
    assert idp.forgot_password(ClientId=c["ClientId"], Username="nobody")["CodeDeliveryDetails"]
    assert error(idp.confirm_forgot_password, ClientId=c["ClientId"], Username="nobody", ConfirmationCode="1",
                 Password=PASSWORD) == "CodeMismatchException"


def test_admin_groups_recovery_and_disable(mcle, idp):
    pool_id, c = make_pool(idp)
    email = address()
    idp.admin_create_user(UserPoolId=pool_id, Username="bob", TemporaryPassword="Temp-Passw0rd",
                          UserAttributes=[{"Name": "email", "Value": email}])
    assert "Temp-Passw0rd" in mailbox(mcle, email)[-1]["text"]
    step = idp.admin_initiate_auth(UserPoolId=pool_id, ClientId=c["ClientId"], AuthFlow="ADMIN_USER_PASSWORD_AUTH",
                                   AuthParameters={"USERNAME": "bob", "PASSWORD": "Temp-Passw0rd"})
    assert step["ChallengeName"] == "NEW_PASSWORD_REQUIRED"
    answer = dict(UserPoolId=pool_id, ClientId=c["ClientId"], ChallengeName=step["ChallengeName"],
                  Session=step["Session"], ChallengeResponses={"USERNAME": "bob", "NEW_PASSWORD": PASSWORD})
    assert idp.admin_respond_to_auth_challenge(**answer)["AuthenticationResult"]["AccessToken"]
    assert error(idp.admin_respond_to_auth_challenge, **answer) == "NotAuthorizedException"

    role = f"arn:aws:iam::{ACCOUNT}:role/readers"
    idp.create_group(UserPoolId=pool_id, GroupName="readers", RoleArn=role, Precedence=2)
    idp.create_group(UserPoolId=pool_id, GroupName="admins", Precedence=1)
    idp.update_group(UserPoolId=pool_id, GroupName="admins", Description="d")
    assert idp.get_group(UserPoolId=pool_id, GroupName="admins")["Group"]["Description"] == "d"
    assert error(idp.create_group, UserPoolId=pool_id, GroupName="admins") == "GroupExistsException"
    for g in ["readers", "admins"]:
        idp.admin_add_user_to_group(UserPoolId=pool_id, Username="bob", GroupName=g)
    assert len(idp.admin_list_groups_for_user(UserPoolId=pool_id, Username="bob")["Groups"]) == 2
    assert [u["Username"] for u in idp.list_users_in_group(UserPoolId=pool_id, GroupName="admins")["Users"]] == ["bob"]
    claims = verify(mcle, pool_id, sign_in(idp, c, "bob")["AuthenticationResult"]["IdToken"], audience=c["ClientId"])
    assert claims["cognito:groups"] == ["admins", "readers"] and claims["cognito:roles"] == [role]
    idp.admin_remove_user_from_group(UserPoolId=pool_id, Username="bob", GroupName="readers")
    idp.delete_group(UserPoolId=pool_id, GroupName="admins")
    assert [g["GroupName"] for g in idp.list_groups(UserPoolId=pool_id)["Groups"]] == ["readers"]

    idp.admin_update_user_attributes(UserPoolId=pool_id, Username="bob", UserAttributes=[
        {"Name": "name", "Value": "Bob"}, {"Name": "email_verified", "Value": "true"}])
    assert idp.list_users(UserPoolId=pool_id, Filter='name ^= "Bo"')["Users"][0]["Username"] == "bob"
    idp.admin_delete_user_attributes(UserPoolId=pool_id, Username="bob", UserAttributeNames=["name"])
    assert idp.list_users(UserPoolId=pool_id, Filter='name = "Bob"')["Users"] == []

    idp.forgot_password(ClientId=c["ClientId"], Username="bob")
    code = code_for(mcle, email)
    reset = dict(ClientId=c["ClientId"], Username="bob", ConfirmationCode=code, Password=PASSWORD + "3")
    idp.confirm_forgot_password(**reset)
    assert error(idp.confirm_forgot_password, **reset) == "ExpiredCodeException"
    assert sign_in(idp, c, "bob", PASSWORD + "3")["AuthenticationResult"]

    idp.admin_reset_user_password(UserPoolId=pool_id, Username="bob")
    assert error(sign_in, idp=idp, c=c, name="bob", password=PASSWORD + "3") == "PasswordResetRequiredException"
    idp.admin_set_user_password(UserPoolId=pool_id, Username="bob", Password=PASSWORD, Permanent=True)
    tokens = sign_in(idp, c, "bob")["AuthenticationResult"]
    idp.admin_disable_user(UserPoolId=pool_id, Username="bob")
    assert idp.admin_get_user(UserPoolId=pool_id, Username="bob")["Enabled"] is False
    assert error(sign_in, idp=idp, c=c, name="bob") == "NotAuthorizedException"
    assert error(idp.get_user, AccessToken=tokens["AccessToken"]) == "NotAuthorizedException"
    idp.admin_enable_user(UserPoolId=pool_id, Username="bob")
    tokens = sign_in(idp, c, "bob")["AuthenticationResult"]
    idp.admin_user_global_sign_out(UserPoolId=pool_id, Username="bob")
    assert error(idp.get_user, AccessToken=tokens["AccessToken"]) == "NotAuthorizedException"
    idp.admin_delete_user(UserPoolId=pool_id, Username="bob")
    assert error(idp.admin_get_user, UserPoolId=pool_id, Username="bob") == "UserNotFoundException"

    email = address()
    idp.sign_up(ClientId=c["ClientId"], Username="cat", Password=PASSWORD,
                UserAttributes=[{"Name": "email", "Value": email}])
    first = code_for(mcle, email)
    idp.resend_confirmation_code(ClientId=c["ClientId"], Username="cat")
    assert len(mailbox(mcle, email)) == 2 and len(first) == 6
    idp.admin_confirm_sign_up(UserPoolId=pool_id, Username="cat")
    assert sign_in(idp, c, "cat")["AuthenticationResult"]


def totp(secret, offset=0):
    step = int(time.time()) // 30 + offset
    mac = hmac.new(base64.b32decode(secret), struct.pack(">q", step), hashlib.sha1).digest()
    at = mac[-1] & 15
    return f"{(struct.unpack('>I', mac[at:at + 4])[0] & 0x7fffffff) % 10**6:06}"


def test_totp(idp):
    pool_id, c = make_pool(idp)
    idp.set_user_pool_mfa_config(UserPoolId=pool_id, MfaConfiguration="OPTIONAL",
                                 SoftwareTokenMfaConfiguration={"Enabled": True})
    assert idp.get_user_pool_mfa_config(UserPoolId=pool_id)["MfaConfiguration"] == "OPTIONAL"
    name = confirmed_user(idp, pool_id)
    access = sign_in(idp, c, name)["AuthenticationResult"]["AccessToken"]
    secret = idp.associate_software_token(AccessToken=access)["SecretCode"]
    assert error(idp.set_user_mfa_preference, AccessToken=access,
                 SoftwareTokenMfaSettings={"Enabled": True}) == "InvalidParameterException"
    assert error(idp.verify_software_token, AccessToken=access, UserCode="abcdef") == "EnableSoftwareTokenMFAException"
    idp.verify_software_token(AccessToken=access, UserCode=totp(secret, -1))
    idp.set_user_mfa_preference(AccessToken=access, SoftwareTokenMfaSettings={"Enabled": True, "PreferredMfa": True})
    step = sign_in(idp, c, name)
    assert step["ChallengeName"] == "SOFTWARE_TOKEN_MFA"
    code = totp(secret)
    answer = dict(ClientId=c["ClientId"], ChallengeName="SOFTWARE_TOKEN_MFA", Session=step["Session"],
                  ChallengeResponses={"USERNAME": name, "SOFTWARE_TOKEN_MFA_CODE": code})
    assert idp.respond_to_auth_challenge(**answer)["AuthenticationResult"]
    answer["Session"] = sign_in(idp, c, name)["Session"]
    assert error(idp.respond_to_auth_challenge, **answer) == "CodeMismatchException"
    idp.admin_set_user_mfa_preference(UserPoolId=pool_id, Username=name, SoftwareTokenMfaSettings={"Enabled": False})
    assert sign_in(idp, c, name)["AuthenticationResult"]

    idp.set_user_pool_mfa_config(UserPoolId=pool_id, MfaConfiguration="ON")
    other = confirmed_user(idp, pool_id)
    step = sign_in(idp, c, other)
    assert step["ChallengeName"] == "MFA_SETUP"
    r = idp.associate_software_token(Session=step["Session"])
    r2 = idp.verify_software_token(Session=r["Session"], UserCode=totp(r["SecretCode"]))
    done = idp.respond_to_auth_challenge(ClientId=c["ClientId"], ChallengeName="MFA_SETUP", Session=r2["Session"],
                                         ChallengeResponses={"USERNAME": other})
    assert done["AuthenticationResult"]["AccessToken"]


def test_an_unverified_enrolment_changes_nothing(idp):
    pool_id, c = make_pool(idp)
    idp.set_user_pool_mfa_config(UserPoolId=pool_id, MfaConfiguration="OPTIONAL",
                                 SoftwareTokenMfaConfiguration={"Enabled": True})
    name = confirmed_user(idp, pool_id)
    access = sign_in(idp, c, name)["AuthenticationResult"]["AccessToken"]
    old = idp.associate_software_token(AccessToken=access)["SecretCode"]
    idp.verify_software_token(AccessToken=access, UserCode=totp(old, -1))
    idp.set_user_mfa_preference(AccessToken=access, SoftwareTokenMfaSettings={"Enabled": True, "PreferredMfa": True})

    new = idp.associate_software_token(AccessToken=access)["SecretCode"]
    step = sign_in(idp, c, name)
    assert step["ChallengeName"] == "SOFTWARE_TOKEN_MFA"
    answer = dict(ClientId=c["ClientId"], ChallengeName="SOFTWARE_TOKEN_MFA", Session=step["Session"],
                  ChallengeResponses={"USERNAME": name, "SOFTWARE_TOKEN_MFA_CODE": totp(new)})
    assert error(idp.respond_to_auth_challenge, **answer) == "CodeMismatchException"
    answer["Session"] = sign_in(idp, c, name)["Session"]
    answer["ChallengeResponses"]["SOFTWARE_TOKEN_MFA_CODE"] = totp(old)
    assert idp.respond_to_auth_challenge(**answer)["AuthenticationResult"]
    # A wrong code abandons nothing either.
    assert error(idp.verify_software_token, AccessToken=access, UserCode="abcdef") == "EnableSoftwareTokenMFAException"
    assert sign_in(idp, c, name)["ChallengeName"] == "SOFTWARE_TOKEN_MFA"


def test_client_secret_hash(idp):
    pool_id, c = make_pool(idp, GenerateSecret=True)
    name = confirmed_user(idp, pool_id)
    assert error(sign_in, idp=idp, c=c, name=name) == "NotAuthorizedException"
    assert error(sign_in, idp=idp, c=c, name=name, SECRET_HASH="nope") == "NotAuthorizedException"
    good = base64.b64encode(hmac.new(c["ClientSecret"].encode(), (name + c["ClientId"]).encode(),
                                     hashlib.sha256).digest()).decode()
    assert sign_in(idp, c, name, SECRET_HASH=good)["AuthenticationResult"]


def test_control_plane_and_unsupported_options(idp):
    pool_id, c = make_pool(idp, pool={"Schema": [{"Name": "tier", "AttributeDataType": "String"}],
                                      "UserPoolTags": {"a": "b"}})
    pool = idp.describe_user_pool(UserPoolId=pool_id)["UserPool"]
    assert pool["Arn"] == arn("cognito-idp", f"userpool/{pool_id}")
    assert "custom:tier" in [a["Name"] for a in pool["SchemaAttributes"]]
    idp.update_user_pool(UserPoolId=pool_id, AutoVerifiedAttributes=["email"], DeletionProtection="ACTIVE")
    assert error(idp.delete_user_pool, UserPoolId=pool_id) == "InvalidParameterException"
    idp.update_user_pool(UserPoolId=pool_id, AutoVerifiedAttributes=["email"])
    assert pool_id in [p["Id"] for p in idp.list_user_pools(MaxResults=60)["UserPools"]]
    updated = idp.update_user_pool_client(UserPoolId=pool_id, ClientId=c["ClientId"], ClientName="renamed")
    assert updated["UserPoolClient"]["ClientName"] == "renamed"
    assert idp.describe_user_pool_client(UserPoolId=pool_id, ClientId=c["ClientId"])["UserPoolClient"]["ClientId"]
    assert len(idp.list_user_pool_clients(UserPoolId=pool_id)["UserPoolClients"]) == 1
    domain = f"d{uuid.uuid4().hex[:8]}"
    idp.create_user_pool_domain(UserPoolId=pool_id, Domain=domain)
    assert idp.describe_user_pool_domain(Domain=domain)["DomainDescription"]["UserPoolId"] == pool_id
    idp.delete_user_pool_domain(UserPoolId=pool_id, Domain=domain)

    for bad in [dict(AllowedOAuthFlows=["implicit"]), dict(SupportedIdentityProviders=["Google"]),
                dict(AnalyticsConfiguration={"ApplicationId": "a"}), dict(AccessTokenValidity=9999)]:
        assert error(idp.create_user_pool_client, UserPoolId=pool_id, ClientName="x", **bad) == \
            "InvalidParameterException", bad
    for bad in [dict(LambdaConfig={"UserMigration": arn("lambda", "function:x")}),
                dict(UserPoolAddOns={"AdvancedSecurityMode": "AUDIT"})]:
        assert error(idp.create_user_pool, PoolName="x", **bad) == "InvalidParameterException", bad
    assert error(idp.initiate_auth, ClientId=c["ClientId"], AuthFlow="CUSTOM_AUTH",
                 AuthParameters={}) == "InvalidParameterException"

    idp.delete_user_pool_client(UserPoolId=pool_id, ClientId=c["ClientId"])
    idp.delete_user_pool(UserPoolId=pool_id)
    assert error(idp.describe_user_pool, UserPoolId=pool_id) == "ResourceNotFoundException"


def test_pools_and_sandboxes_are_isolated(mcle, idp, sandbox):
    url, box = sandbox
    headers = {"x-mcle-sandbox": box["id"]}
    inside = client(url, headers=headers)
    pool_id, c = make_pool(inside)
    other_pool, other = make_pool(idp)
    email = address()
    # Public calls carry no credential and no header: the client id says where they belong.
    idp.sign_up(ClientId=c["ClientId"], Username="eve", Password=PASSWORD,
                UserAttributes=[{"Name": "email", "Value": email}])
    idp.confirm_sign_up(ClientId=c["ClientId"], Username="eve", ConfirmationCode=code_for(url, email, headers))
    tokens = sign_in(idp, c, "eve")["AuthenticationResult"]
    assert idp.get_user(AccessToken=tokens["AccessToken"])["Username"] == "eve"
    assert error(idp.describe_user_pool, UserPoolId=pool_id) == "ResourceNotFoundException"
    assert error(sign_in, idp=idp, c=other, name="eve") == "UserNotFoundException"
    assert error(idp.initiate_auth, ClientId=other["ClientId"], AuthFlow="REFRESH_TOKEN_AUTH",
                 AuthParameters={"REFRESH_TOKEN": tokens["RefreshToken"]}) == "NotAuthorizedException"
    assert error(idp.admin_initiate_auth, UserPoolId=other_pool, ClientId=c["ClientId"],
                 AuthFlow="ADMIN_USER_PASSWORD_AUTH", AuthParameters={}) == "ResourceNotFoundException"
    with pytest.raises(jwt.InvalidTokenError):
        key = jwt.PyJWKSet.from_dict(requests.get(f"{url}/{other_pool}/.well-known/jwks.json").json()).keys[0].key
        jwt.decode(tokens["AccessToken"], key, algorithms=["RS256"])


def test_oauth_endpoints(mcle, idp):
    pool_id = idp.create_user_pool(PoolName="o")["UserPool"]["Id"]
    idp.create_resource_server(UserPoolId=pool_id, Identifier="api", Name="api",
                               Scopes=[{"ScopeName": "read", "ScopeDescription": "r"}])
    idp.update_resource_server(UserPoolId=pool_id, Identifier="api", Name="api2")
    assert idp.describe_resource_server(UserPoolId=pool_id, Identifier="api")["ResourceServer"]["Name"] == "api2"
    assert len(idp.list_resource_servers(UserPoolId=pool_id, MaxResults=10)["ResourceServers"]) == 1
    machine = idp.create_user_pool_client(
        UserPoolId=pool_id, ClientName="m", GenerateSecret=True, AllowedOAuthFlowsUserPoolClient=True,
        AllowedOAuthFlows=["client_credentials"], AllowedOAuthScopes=["api/read"])["UserPoolClient"]
    token_url = f"{mcle}/oauth2/token"
    auth = (machine["ClientId"], machine["ClientSecret"])
    body = {"grant_type": "client_credentials"}
    r = requests.post(token_url, data=body, auth=auth).json()
    assert verify(mcle, pool_id, r["access_token"])["scope"] == "api/read"
    assert requests.post(token_url, data=body, auth=(auth[0], "nope")).json() == {"error": "invalid_client"}
    assert requests.post(token_url, data={**body, "scope": "api/write"}, auth=auth).json() == {"error": "invalid_scope"}
    idp.delete_resource_server(UserPoolId=pool_id, Identifier="api")

    web = idp.create_user_pool_client(
        UserPoolId=pool_id, ClientName="w", AllowedOAuthFlowsUserPoolClient=True, AllowedOAuthFlows=["code"],
        AllowedOAuthScopes=["openid", "email"], CallbackURLs=[CALLBACK], LogoutURLs=[CALLBACK])["UserPoolClient"]
    name = confirmed_user(idp, pool_id)
    verifier = uuid.uuid4().hex * 2
    challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).decode().rstrip("=")
    query = {"client_id": web["ClientId"], "redirect_uri": CALLBACK, "response_type": "code", "scope": "openid email",
             "state": "s<\"", "code_challenge": challenge, "code_challenge_method": "S256"}

    for bad in [CALLBACK + "/x", CALLBACK + "?a=1", "http://evil.example/cb"]:
        r = requests.get(f"{mcle}/oauth2/authorize", params={**query, "redirect_uri": bad}, allow_redirects=False)
        assert r.status_code == 400 and "location" not in r.headers
    r = requests.get(f"{mcle}/oauth2/authorize", params=query, allow_redirects=False)
    assert r.status_code == 302 and r.headers["location"].startswith("/login?")
    page = requests.get(mcle + r.headers["location"])
    assert page.status_code == 200 and "s<\"" not in page.text and "s&lt;&quot;" in page.text
    r = requests.post(f"{mcle}/login", data={**query, "username": name, "password": "bad"}, allow_redirects=False)
    assert r.status_code == 400 and "location" not in r.headers

    def code():
        r = requests.post(f"{mcle}/login", data={**query, "username": name, "password": PASSWORD},
                          allow_redirects=False)
        assert r.status_code == 302
        got = urllib.parse.parse_qs(urllib.parse.urlsplit(r.headers["location"]).query)
        assert got["state"] == ["s<\""]
        return got["code"][0]

    exchange = {"grant_type": "authorization_code", "client_id": web["ClientId"], "redirect_uri": CALLBACK}
    for wrong in [{"code_verifier": "wrong"}, {}, {"code_verifier": verifier, "redirect_uri": CALLBACK + "x"}]:
        r = requests.post(token_url, data={**exchange, "code": code(), **wrong})
        assert r.json() == {"error": "invalid_grant"}, wrong
    once = code()
    r = requests.post(token_url, data={**exchange, "code": once, "code_verifier": verifier})
    tokens = r.json()
    assert verify(mcle, pool_id, tokens["id_token"], audience=web["ClientId"])["cognito:username"] == name
    again = requests.post(token_url, data={**exchange, "code": once, "code_verifier": verifier})
    assert again.json() == {"error": "invalid_grant"}
    bearer = {"Authorization": f"Bearer {tokens['access_token']}"}
    assert requests.get(f"{mcle}/oauth2/userInfo", headers=bearer).json()["username"] == name
    assert requests.get(f"{mcle}/oauth2/userInfo").status_code == 401
    # OAuth scopes do not reach the self-service API.
    assert error(idp.get_user, AccessToken=tokens["access_token"]) == "NotAuthorizedException"
    refresh = {"grant_type": "refresh_token", "client_id": web["ClientId"], "refresh_token": tokens["refresh_token"]}
    assert requests.post(token_url, data=refresh).json()["access_token"]
    assert requests.post(f"{mcle}/oauth2/revoke",
                         data={"client_id": web["ClientId"], "token": tokens["refresh_token"]}).status_code == 200
    assert requests.post(token_url, data=refresh).json() == {"error": "invalid_grant"}
    out = requests.get(f"{mcle}/logout", params={"client_id": web["ClientId"], "logout_uri": CALLBACK},
                       allow_redirects=False)
    assert out.status_code == 302 and out.headers["location"] == CALLBACK
    assert requests.get(f"{mcle}/logout", params={"client_id": web["ClientId"], "logout_uri": "http://x/"},
                        allow_redirects=False).status_code == 400


TRIGGERS = """
def handler(event, context):
    source, r = event["triggerSource"], event["response"]
    if event["userName"] == "blocked":
        raise Exception("not welcome")
    if source.startswith("PreSignUp"):
        r["autoConfirmUser"] = True
        r["autoVerifyEmail"] = True
    if source.startswith("TokenGeneration"):
        r["claimsOverrideDetails"] = {"claimsToAddOrOverride": {"tenant": "t1", "sub": "forged"},
                                      "claimsToSuppress": ["email"]}
    return event
"""


def test_lambda_triggers(mcle, idp):
    lam = client(mcle, "lambda")
    fn = function(lam, TRIGGERS)
    pool_id, c = make_pool(idp, pool={"LambdaConfig": {"PreSignUp": fn, "PreTokenGeneration": fn}})
    attributes = [{"Name": "email", "Value": address()}]
    r = idp.sign_up(ClientId=c["ClientId"], Username="dot", Password=PASSWORD, UserAttributes=attributes)
    assert r["UserConfirmed"] is True
    claims = verify(mcle, pool_id, sign_in(idp, c, "dot")["AuthenticationResult"]["IdToken"], audience=c["ClientId"])
    assert claims["tenant"] == "t1" and claims["sub"] == r["UserSub"] and "email" not in claims
    assert error(idp.sign_up, ClientId=c["ClientId"], Username="blocked",
                 Password=PASSWORD) == "UserLambdaValidationException"
    assert error(idp.admin_get_user, UserPoolId=pool_id, Username="blocked") == "UserNotFoundException"
    lam.delete_function(FunctionName=fn)


def test_api_gateway_jwt_authorizer(mcle, idp):
    pool_id, c = make_pool(idp)
    name = confirmed_user(idp, pool_id)
    tokens = sign_in(idp, c, name)["AuthenticationResult"]
    gw, lam = client(mcle, "apigatewayv2"), client(mcle, "lambda")
    fn = function(lam, ECHO)
    allow(lam, fn)
    api, invoke = make_api(gw, mcle)
    authorizer = gw.create_authorizer(
        ApiId=api, Name="cognito", AuthorizerType="JWT", IdentitySource=["$request.header.Authorization"],
        JwtConfiguration={"Issuer": f"{mcle}/{pool_id}", "Audience": [c["ClientId"]]})["AuthorizerId"]
    lambda_route(gw, api, fn, "GET /me", AuthorizationType="JWT", AuthorizerId=authorizer)
    gw.create_stage(ApiId=api, StageName="$default", AutoDeploy=True)
    for token in [tokens["IdToken"], tokens["AccessToken"]]:
        r = invoke("GET", "/me", headers={"Authorization": f"Bearer {token}"})
        assert r.status_code == 200, r.text
        assert r.json()["requestContext"]["authorizer"]["jwt"]["claims"]["token_use"]
    _, stranger = make_pool(idp)
    foreign = sign_in(idp, stranger, confirmed_user(idp, stranger["UserPoolId"]))["AuthenticationResult"]
    r = invoke("GET", "/me", headers={"Authorization": f"Bearer {foreign['IdToken']}"})
    assert r.status_code == 401
    lam.delete_function(FunctionName=fn)


@pytest.fixture(scope="module")
def url():
    yield from start({"MCLE_IAM": "enforce"})


def test_iam_enforce(url):
    root = client(url)
    pool_id, c = make_pool(root)
    other, _ = make_pool(root)
    pools = arn("cognito-idp", f"userpool/{pool_id}")

    def create(idp, pool=pool_id):
        idp.admin_create_user(UserPoolId=pool, Username=f"u{uuid.uuid4().hex[:8]}", MessageAction="SUPPRESS")

    allowed = client(url, **user(url, ["cognito-idp:AdminCreateUser"], [pools]))
    create(allowed)
    assert error(create, idp=allowed, pool=other) == "AccessDeniedException"
    denied = client(url, **user(url, ["cognito-idp:*"], ["*"], extra=[
        {"Effect": "Deny", "Action": "cognito-idp:AdminCreateUser", "Resource": pools}]))
    assert error(create, idp=denied) == "AccessDeniedException"
    create(denied, other)

    # Sign-up and sign-in need no permission.
    nobody = client(url, **user(url, ["s3:ListAllMyBuckets"], ["*"]))
    nobody.sign_up(ClientId=c["ClientId"], Username="f", Password=PASSWORD)
    root.admin_confirm_sign_up(UserPoolId=pool_id, Username="f")
    tokens = sign_in(nobody, c, "f")["AuthenticationResult"]
    assert nobody.get_user(AccessToken=tokens["AccessToken"])["Username"] == "f"
    assert error(nobody.admin_get_user, UserPoolId=pool_id, Username="f") == "AccessDeniedException"

    role = f"arn:aws:iam::{ACCOUNT}:role/grouped"
    without = client(url, **user(url, ["cognito-idp:CreateGroup"], [pools]))
    assert error(without.create_group, UserPoolId=pool_id, GroupName="g",
                 RoleArn=role) in ("AccessDenied", "AccessDeniedException")
    passing = client(url, **user(url, ["cognito-idp:CreateGroup"], [pools], extra=[
        {"Effect": "Allow", "Action": "iam:PassRole", "Resource": role,
         "Condition": {"StringEquals": {"iam:PassedToService": "cognito-identity.amazonaws.com"}}}]))
    passing.create_group(UserPoolId=pool_id, GroupName="g", RoleArn=role)


def test_identity_pools(url, mcle, idp):
    """Run against the enforcing emulator, so the credentials are held to the role."""
    root, iam = client(url), client(url, "iam")
    identity = client(url, "cognito-identity")
    pool_id, c = make_pool(root)
    provider = f"cognito-idp.{REGION}.amazonaws.com/{pool_id}"
    ident = identity.create_identity_pool(
        IdentityPoolName="i", AllowUnauthenticatedIdentities=True,
        CognitoIdentityProviders=[{"ProviderName": provider, "ClientId": c["ClientId"]}])["IdentityPoolId"]
    assert identity.describe_identity_pool(IdentityPoolId=ident)["IdentityPoolName"] == "i"
    assert ident in [p["IdentityPoolId"] for p in identity.list_identity_pools(MaxResults=60)["IdentityPools"]]
    social = identity.create_identity_pool(IdentityPoolName="x", AllowUnauthenticatedIdentities=True,
                                           SupportedLoginProviders={"accounts.google.com": "a"})
    assert error(identity.get_id, IdentityPoolId=social["IdentityPoolId"],
                 Logins={"accounts.google.com": "t"}) == "InvalidParameterException"

    def role(name, amr, action):
        trust = {"Version": "2012-10-17", "Statement": [{
            "Effect": "Allow", "Principal": {"Federated": "cognito-identity.amazonaws.com"},
            "Action": "sts:AssumeRoleWithWebIdentity",
            "Condition": {"StringEquals": {"cognito-identity.amazonaws.com:aud": ident},
                          "ForAnyValue:StringLike": {"cognito-identity.amazonaws.com:amr": amr}}}]}
        arn_ = iam.create_role(RoleName=name, AssumeRolePolicyDocument=json.dumps(trust))["Role"]["Arn"]
        iam.put_role_policy(RoleName=name, PolicyName="p", PolicyDocument=json.dumps(
            {"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": action, "Resource": "*"}]}))
        return arn_

    signed_in = role("signed-in", "authenticated", "sqs:ListQueues")
    guest = role("guest", "unauthenticated", "sns:ListTopics")
    limited = client(url, "cognito-identity",
                     **user(url, ["cognito-identity:SetIdentityPoolRoles"], ["*"]))
    roles = {"authenticated": signed_in, "unauthenticated": guest}
    assert error(limited.set_identity_pool_roles, IdentityPoolId=ident,
                 Roles=roles) in ("AccessDenied", "AccessDeniedException")
    pools = f"arn:aws:cognito-identity:{REGION}:{ACCOUNT}:identitypool/"
    scoped = client(url, "cognito-identity", **user(
        url, ["cognito-identity:SetIdentityPoolRoles", "cognito-identity:DescribeIdentityPool"], [pools + ident],
        extra=[{"Effect": "Allow", "Action": "iam:PassRole", "Resource": guest}]))
    scoped.set_identity_pool_roles(IdentityPoolId=ident, Roles={"unauthenticated": guest})
    scoped.describe_identity_pool(IdentityPoolId=ident)
    assert error(scoped.set_identity_pool_roles, IdentityPoolId=ident,
                 Roles=roles) in ("AccessDenied", "AccessDeniedException")
    other = identity.create_identity_pool(IdentityPoolName="o", AllowUnauthenticatedIdentities=False)
    assert error(scoped.describe_identity_pool,
                 IdentityPoolId=other["IdentityPoolId"]) in ("AccessDenied", "AccessDeniedException")
    blocked = client(url, "cognito-identity", **user(url, ["cognito-identity:*"], ["*"], extra=[
        {"Effect": "Deny", "Action": "cognito-identity:DescribeIdentityPool", "Resource": pools + ident}]))
    assert error(blocked.describe_identity_pool, IdentityPoolId=ident) in ("AccessDenied", "AccessDeniedException")
    blocked.describe_identity_pool(IdentityPoolId=other["IdentityPoolId"])
    identity.set_identity_pool_roles(IdentityPoolId=ident, Roles=roles)
    assert identity.get_identity_pool_roles(IdentityPoolId=ident)["Roles"] == roles

    def assumed(identity_id, **kw):
        k = identity.get_credentials_for_identity(IdentityId=identity_id, **kw)["Credentials"]
        return {"aws_access_key_id": k["AccessKeyId"], "aws_secret_access_key": k["SecretKey"],
                "aws_session_token": k["SessionToken"]}

    anonymous = identity.get_id(IdentityPoolId=ident)["IdentityId"]
    keys = assumed(anonymous)
    assert client(url, "sts", **keys).get_caller_identity()["Arn"].endswith(
        "assumed-role/guest/CognitoIdentityCredentials")
    client(url, "sns", **keys).list_topics()
    assert error(client(url, "sqs", **keys).list_queues) in ("AccessDenied", "AccessDeniedException")

    name = confirmed_user(root, pool_id)
    tokens = sign_in(root, c, name)["AuthenticationResult"]
    logins = {provider: tokens["IdToken"]}
    who = identity.get_id(IdentityPoolId=ident, Logins=logins)["IdentityId"]
    assert who != anonymous and identity.get_id(IdentityPoolId=ident, Logins=logins)["IdentityId"] == who
    client(url, "sqs", **assumed(who, Logins=logins)).list_queues()
    assert error(identity.get_credentials_for_identity, IdentityId=who) == "NotAuthorizedException"
    for bad in [tokens["AccessToken"], "a.b.c"]:
        assert error(identity.get_id, IdentityPoolId=ident, Logins={provider: bad}) == "NotAuthorizedException"
    _, elsewhere = make_pool(root)
    foreign = sign_in(root, elsewhere, confirmed_user(root, elsewhere["UserPoolId"]))["AuthenticationResult"]
    assert error(identity.get_id, IdentityPoolId=ident,
                 Logins={provider: foreign["IdToken"]}) == "NotAuthorizedException"

    # A role that does not trust this pool is not handed out.
    identity.set_identity_pool_roles(IdentityPoolId=ident, Roles={"unauthenticated": signed_in})
    assert error(identity.get_credentials_for_identity,
                 IdentityId=anonymous) == "InvalidIdentityPoolConfigurationException"
    identity.update_identity_pool(IdentityPoolId=ident, IdentityPoolName="j", AllowUnauthenticatedIdentities=False)
    assert error(identity.get_id, IdentityPoolId=ident) == "NotAuthorizedException"
    identity.delete_identity_pool(IdentityPoolId=ident)
    assert error(identity.describe_identity_pool, IdentityPoolId=ident) == "ResourceNotFoundException"


def test_nothing_issued_in_one_sandbox_works_in_another(url, sandbox):
    url_, box = sandbox
    del url_  # the enforcing emulator is the one under test
    box = requests.post(f"{url}/_mcle/sandboxes", json={}).json()
    elsewhere = {"x-mcle-sandbox": box["id"]}
    root, other = client(url), client(url, headers=elsewhere)
    pool_id, c = make_pool(root)
    name = confirmed_user(root, pool_id)
    tokens = sign_in(root, c, name)["AuthenticationResult"]
    for call, kw in [
        (other.get_user, {"AccessToken": tokens["AccessToken"]}),
        (other.initiate_auth, {"ClientId": c["ClientId"], "AuthFlow": "REFRESH_TOKEN_AUTH",
                               "AuthParameters": {"REFRESH_TOKEN": tokens["RefreshToken"]}}),
        (other.initiate_auth, {"ClientId": c["ClientId"], "AuthFlow": "USER_PASSWORD_AUTH",
                               "AuthParameters": {"USERNAME": name, "PASSWORD": PASSWORD}}),
    ]:
        assert error(call, **kw) in ("NotAuthorizedException", "ResourceNotFoundException")

    # Identity pool credentials are of the sandbox that issued them.
    iam = client(url, "iam")
    trust = {"Version": "2012-10-17", "Statement": [{
        "Effect": "Allow", "Principal": {"Federated": "cognito-identity.amazonaws.com"},
        "Action": "sts:AssumeRoleWithWebIdentity"}]}
    allow_all = json.dumps({"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "*", "Resource": "*"}]})
    identity = client(url, "cognito-identity")
    ident = identity.create_identity_pool(IdentityPoolName="s", AllowUnauthenticatedIdentities=True)["IdentityPoolId"]
    role = iam.create_role(RoleName="sandboxed", AssumeRolePolicyDocument=json.dumps(trust))["Role"]["Arn"]
    identity.set_identity_pool_roles(IdentityPoolId=ident, Roles={"unauthenticated": role})
    who = identity.get_id(IdentityPoolId=ident)["IdentityId"]
    assert error(client(url, "cognito-identity", headers=elsewhere).get_credentials_for_identity,
                 IdentityId=who) == "ResourceNotFoundException"
    k = identity.get_credentials_for_identity(IdentityId=who)["Credentials"]
    keys = {"aws_access_key_id": k["AccessKeyId"], "aws_secret_access_key": k["SecretKey"],
            "aws_session_token": k["SessionToken"]}
    # The other sandbox has a role of the same name that may do anything.
    there = client(url, "iam", headers=elsewhere)
    there.create_role(RoleName="sandboxed", AssumeRolePolicyDocument=json.dumps(trust))
    there.put_role_policy(RoleName="sandboxed", PolicyName="p", PolicyDocument=allow_all)
    assert error(client(url, "sqs", headers=elsewhere, **keys).list_queues) in ("AccessDenied", "AccessDeniedException")
