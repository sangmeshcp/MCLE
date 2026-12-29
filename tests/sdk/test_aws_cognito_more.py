# verifies(L2): aws/cognitoidp: AddCustomAttributes, ConfirmDevice, GetDevice, ListDevices, ForgetDevice, UpdateDeviceStatus
# verifies(L2): aws/cognitoidp: AdminGetDevice, AdminListDevices, AdminForgetDevice, AdminUpdateDeviceStatus
# verifies(L2): aws/cognitoidp: CreateIdentityProvider, UpdateIdentityProvider, DescribeIdentityProvider, DeleteIdentityProvider
# verifies(L2): aws/cognitoidp: ListIdentityProviders, GetIdentityProviderByIdentifier, AdminLinkProviderForUser, AdminDisableProviderForUser
# verifies(L2): aws/cognitoidp: SetUICustomization, GetUICustomization, TagResource, UntagResource, ListTagsForResource
# verifies(L2): aws/cognitoidp: GetUserAttributeVerificationCode, VerifyUserAttribute
# verifies(L2): aws/cognitoidentity: GetOpenIdToken, GetOpenIdTokenForDeveloperIdentity, LookupDeveloperIdentity
# verifies(L2): aws/cognitoidentity: MergeDeveloperIdentities, UnlinkDeveloperIdentity, UnlinkIdentity, DescribeIdentity
# verifies(L2): aws/cognitoidentity: ListIdentities, DeleteIdentities, TagResource, UntagResource, ListTagsForResource
# verifies(L2): aws/cognitoidentity: GetPrincipalTagAttributeMap, SetPrincipalTagAttributeMap
import json
import uuid

from test_aws_apigatewayv2 import function
from test_aws_cognito import (PASSWORD, address, client, code_for, confirmed_user, error, make_pool, sign_in,
                              verify, url)  # noqa: F401
from test_aws_iam_resources import ACCOUNT, REGION, arn, user

CUSTOM = """
def handler(event, context):
    source, req, res = event["triggerSource"], event["request"], event["response"]
    if source.startswith("DefineAuthChallenge"):
        answers = req["session"]
        if answers and answers[-1]["challengeResult"]:
            res["issueTokens"] = True
        elif len(answers) >= 2:
            res["failAuthentication"] = True
        else:
            res["challengeName"] = "CUSTOM_CHALLENGE"
    elif source.startswith("CreateAuthChallenge"):
        res["publicChallengeParameters"] = {"question": "answer?"}
        res["privateChallengeParameters"] = {"answer": "42"}
    else:
        res["answerCorrect"] = req["challengeAnswer"] == req["privateChallengeParameters"]["answer"]
    return event
"""


def test_custom_authentication(mcle):
    idp, lam = client(mcle), client(mcle, "lambda")
    fn = function(lam, CUSTOM)
    triggers = {k: fn for k in ["DefineAuthChallenge", "CreateAuthChallenge", "VerifyAuthChallengeResponse"]}
    pool_id, c = make_pool(idp, flows=["ALLOW_CUSTOM_AUTH"], pool={"LambdaConfig": triggers})
    name = confirmed_user(idp, pool_id)

    def start():
        return idp.initiate_auth(ClientId=c["ClientId"], AuthFlow="CUSTOM_AUTH",
                                 AuthParameters={"USERNAME": name})

    def answer(challenge, value):
        return idp.respond_to_auth_challenge(
            ClientId=c["ClientId"], ChallengeName="CUSTOM_CHALLENGE", Session=challenge["Session"],
            ChallengeResponses={"USERNAME": name, "ANSWER": value})

    first = start()
    assert first["ChallengeName"] == "CUSTOM_CHALLENGE" and first["ChallengeParameters"]["question"] == "answer?"
    second = answer(first, "41")
    assert second["ChallengeName"] == "CUSTOM_CHALLENGE"
    assert error(answer, challenge=first, value="42") == "NotAuthorizedException"  # a session is used once
    tokens = answer(second, "42")["AuthenticationResult"]
    assert verify(mcle, pool_id, tokens["IdToken"], audience=c["ClientId"])["cognito:username"] == name
    third = answer(start(), "no")
    assert error(answer, challenge=third, value="no") == "NotAuthorizedException"
    lam.delete_function(FunctionName=fn)


def test_email_and_sms_factors(mcle):
    idp = client(mcle)
    pool_id, c = make_pool(idp)
    idp.set_user_pool_mfa_config(UserPoolId=pool_id, MfaConfiguration="OPTIONAL",
                                 EmailMfaConfiguration={"Message": "{####}"})
    assert idp.get_user_pool_mfa_config(UserPoolId=pool_id)["EmailMfaConfiguration"]
    email, name = address(), f"u{uuid.uuid4().hex[:8]}"
    confirmed_user(idp, pool_id, name, email)
    idp.admin_set_user_mfa_preference(UserPoolId=pool_id, Username=name,
                                      EmailMfaSettings={"Enabled": True, "PreferredMfa": True})
    assert error(idp.admin_set_user_mfa_preference, UserPoolId=pool_id, Username=name,
                 SMSMfaSettings={"Enabled": True}) == "InvalidParameterException"
    got = idp.admin_get_user(UserPoolId=pool_id, Username=name)
    assert got["UserMFASettingList"] == ["EMAIL_OTP"] and got["PreferredMfaSetting"] == "EMAIL_OTP"
    challenge = sign_in(idp, c, name)
    assert challenge["ChallengeName"] == "EMAIL_OTP"
    done = idp.respond_to_auth_challenge(
        ClientId=c["ClientId"], ChallengeName="EMAIL_OTP", Session=challenge["Session"],
        ChallengeResponses={"USERNAME": name, "EMAIL_OTP_CODE": code_for(mcle, email)})
    assert done["AuthenticationResult"]["AccessToken"]

    number = "+15555550100"
    idp.admin_update_user_attributes(UserPoolId=pool_id, Username=name,
                                     UserAttributes=[{"Name": "phone_number", "Value": number}])
    idp.admin_set_user_mfa_preference(UserPoolId=pool_id, Username=name,
                                      SMSMfaSettings={"Enabled": True},
                                      EmailMfaSettings={"Enabled": True, "PreferredMfa": False})
    choose = sign_in(idp, c, name)
    assert choose["ChallengeName"] == "SELECT_MFA_TYPE"
    assert json.loads(choose["ChallengeParameters"]["MFAS_CAN_CHOOSE"]) == ["SMS_MFA", "EMAIL_OTP"]
    sms = idp.respond_to_auth_challenge(ClientId=c["ClientId"], ChallengeName="SELECT_MFA_TYPE",
                                        Session=choose["Session"],
                                        ChallengeResponses={"USERNAME": name, "ANSWER": "SMS_MFA"})
    assert sms["ChallengeName"] == "SMS_MFA"
    assert idp.respond_to_auth_challenge(
        ClientId=c["ClientId"], ChallengeName="SMS_MFA", Session=sms["Session"],
        ChallengeResponses={"USERNAME": name, "SMS_MFA_CODE": code_for(mcle, number)})["AuthenticationResult"]


def test_devices(mcle):
    idp = client(mcle)
    pool_id, c = make_pool(idp, pool={"DeviceConfiguration": {"DeviceOnlyRememberedOnUserPrompt": True}})
    name = confirmed_user(idp, pool_id)
    tokens = sign_in(idp, c, name)["AuthenticationResult"]
    key = tokens["NewDeviceMetadata"]["DeviceKey"]
    access = tokens["AccessToken"]
    assert idp.list_devices(AccessToken=access)["Devices"] == []
    assert idp.confirm_device(AccessToken=access, DeviceKey=key, DeviceName="laptop")["UserConfirmationNecessary"]
    [device] = idp.list_devices(AccessToken=access)["Devices"]
    assert {"Name": "device_status", "Value": "not_remembered"} in device["DeviceAttributes"]
    idp.update_device_status(AccessToken=access, DeviceKey=key, DeviceRememberedStatus="remembered")
    got = idp.get_device(AccessToken=access, DeviceKey=key)["Device"]
    assert {"Name": "device_status", "Value": "remembered"} in got["DeviceAttributes"]
    who = {"UserPoolId": pool_id, "Username": name}
    assert idp.admin_get_device(DeviceKey=key, **who)["Device"]["DeviceKey"] == key
    assert len(idp.admin_list_devices(**who)["Devices"]) == 1
    idp.admin_update_device_status(DeviceKey=key, DeviceRememberedStatus="not_remembered", **who)
    idp.forget_device(AccessToken=access, DeviceKey=key)
    assert error(idp.admin_forget_device, DeviceKey=key, **who) == "ResourceNotFoundException"


def test_providers_attributes_tags_and_verification(mcle):
    idp = client(mcle)
    pool_id, c = make_pool(idp)
    google = dict(UserPoolId=pool_id, ProviderName="Google")
    made = idp.create_identity_provider(ProviderType="Google", ProviderDetails={"client_id": "x"},
                                        AttributeMapping={"email": "email"}, IdpIdentifiers=["g"], **google)
    assert made["IdentityProvider"]["ProviderType"] == "Google"
    assert error(idp.create_identity_provider, ProviderType="Google", ProviderDetails={},
                 **google) == "DuplicateProviderException"
    idp.update_identity_provider(ProviderDetails={"client_id": "y"}, **google)
    assert idp.describe_identity_provider(**google)["IdentityProvider"]["ProviderDetails"] == {"client_id": "y"}
    assert idp.get_identity_provider_by_identifier(
        UserPoolId=pool_id, IdpIdentifier="g")["IdentityProvider"]["ProviderName"] == "Google"
    assert [p["ProviderName"] for p in idp.list_identity_providers(UserPoolId=pool_id)["Providers"]] == ["Google"]
    idp.update_user_pool_client(UserPoolId=pool_id, ClientId=c["ClientId"],
                                SupportedIdentityProviders=["COGNITO", "Google"],
                                ExplicitAuthFlows=["ALLOW_USER_PASSWORD_AUTH"])
    idp.update_user_pool(UserPoolId=pool_id, AutoVerifiedAttributes=["email"])
    assert idp.list_identity_providers(UserPoolId=pool_id)["Providers"], "an update keeps the providers"

    name = confirmed_user(idp, pool_id)
    source = {"ProviderName": "Google", "ProviderAttributeName": "Cognito_Subject", "ProviderAttributeValue": "123"}
    idp.admin_link_provider_for_user(
        UserPoolId=pool_id, SourceUser=source,
        DestinationUser={"ProviderName": "Cognito", "ProviderAttributeValue": name})
    linked = {a["Name"]: a["Value"] for a in idp.admin_get_user(UserPoolId=pool_id, Username=name)["UserAttributes"]}
    assert json.loads(linked["identities"])[0]["userId"] == "123"
    idp.admin_disable_provider_for_user(UserPoolId=pool_id, User=source)
    idp.delete_identity_provider(**google)
    assert error(idp.describe_identity_provider, **google) == "ResourceNotFoundException"

    idp.add_custom_attributes(UserPoolId=pool_id, CustomAttributes=[{"Name": "plan", "AttributeDataType": "String"}])
    names = [a["Name"] for a in idp.describe_user_pool(UserPoolId=pool_id)["UserPool"]["SchemaAttributes"]]
    assert "custom:plan" in names
    assert error(idp.add_custom_attributes, UserPoolId=pool_id,
                 CustomAttributes=[{"Name": "plan"}]) == "InvalidParameterException"

    pool_arn = arn("cognito-idp", f"userpool/{pool_id}")
    idp.tag_resource(ResourceArn=pool_arn, Tags={"a": "1", "b": "2"})
    idp.untag_resource(ResourceArn=pool_arn, TagKeys=["a"])
    assert idp.list_tags_for_resource(ResourceArn=pool_arn)["Tags"] == {"b": "2"}
    idp.set_ui_customization(UserPoolId=pool_id, CSS=".label {}")
    assert idp.get_ui_customization(UserPoolId=pool_id)["UICustomization"]["CSS"] == ".label {}"

    email, name = address(), f"u{uuid.uuid4().hex[:8]}"
    idp.admin_create_user(UserPoolId=pool_id, Username=name, MessageAction="SUPPRESS",
                          UserAttributes=[{"Name": "email", "Value": email}])
    idp.admin_set_user_password(UserPoolId=pool_id, Username=name, Password=PASSWORD, Permanent=True)
    idp.update_user_pool_client(UserPoolId=pool_id, ClientId=c["ClientId"],
                                ExplicitAuthFlows=["ALLOW_USER_PASSWORD_AUTH"])
    access = sign_in(idp, c, name)["AuthenticationResult"]["AccessToken"]
    idp.get_user_attribute_verification_code(AccessToken=access, AttributeName="email")
    idp.verify_user_attribute(AccessToken=access, AttributeName="email", Code=code_for(mcle, email))
    got = {a["Name"]: a["Value"] for a in idp.get_user(AccessToken=access)["UserAttributes"]}
    assert got["email_verified"] == "true"


def test_developer_identities_classic_flow_and_role_mappings(mcle):
    idp, identity, iam = client(mcle), client(mcle, "cognito-identity"), client(mcle, "iam")
    user_pool, c = make_pool(idp)
    provider = f"cognito-idp.{REGION}.amazonaws.com/{user_pool}"
    pool = identity.create_identity_pool(
        IdentityPoolName="dev", AllowUnauthenticatedIdentities=True, AllowClassicFlow=True,
        DeveloperProviderName="login.me",
        CognitoIdentityProviders=[{"ProviderName": provider, "ClientId": c["ClientId"]}])["IdentityPoolId"]

    first = identity.get_open_id_token_for_developer_identity(IdentityPoolId=pool, Logins={"login.me": "u1"})
    who = first["IdentityId"]
    again = identity.get_open_id_token_for_developer_identity(IdentityPoolId=pool, Logins={"login.me": "u1"})
    assert again["IdentityId"] == who and first["Token"].count(".") == 2
    other = identity.get_open_id_token_for_developer_identity(IdentityPoolId=pool,
                                                              Logins={"login.me": "u2"})["IdentityId"]
    assert other != who
    assert error(identity.get_open_id_token_for_developer_identity, IdentityPoolId=pool, IdentityId=who,
                 Logins={"login.me": "u2"}) == "DeveloperUserAlreadyRegisteredException"
    assert identity.lookup_developer_identity(
        IdentityPoolId=pool, DeveloperUserIdentifier="u1", MaxResults=10)["IdentityId"] == who

    def role(name, amr):
        trust = {"Version": "2012-10-17", "Statement": [{
            "Effect": "Allow", "Principal": {"Federated": "cognito-identity.amazonaws.com"},
            "Action": "sts:AssumeRoleWithWebIdentity",
            "Condition": {"ForAnyValue:StringLike": {"cognito-identity.amazonaws.com:amr": amr}}}]}
        return iam.create_role(RoleName=name, AssumeRolePolicyDocument=json.dumps(trust))["Role"]["Arn"]

    suffix = uuid.uuid4().hex[:6]
    plain, admin = role(f"plain{suffix}", "authenticated"), role(f"admin{suffix}", "authenticated")
    guest = role(f"guest{suffix}", "unauthenticated")
    mapping = {f"{provider}:{c['ClientId']}": {
        "Type": "Rules", "AmbiguousRoleResolution": "AuthenticatedRole",
        "RulesConfiguration": {"Rules": [{"Claim": "email", "MatchType": "StartsWith", "Value": "boss",
                                          "RoleARN": admin}]}}}
    identity.set_identity_pool_roles(IdentityPoolId=pool, Roles={"authenticated": plain, "unauthenticated": guest},
                                     RoleMappings=mapping)
    assert identity.get_identity_pool_roles(IdentityPoolId=pool)["RoleMappings"] == mapping

    def assumed(identity_id, **kw):
        k = identity.get_credentials_for_identity(IdentityId=identity_id, **kw)["Credentials"]
        return client(mcle, "sts", aws_access_key_id=k["AccessKeyId"], aws_secret_access_key=k["SecretKey"],
                      aws_session_token=k["SessionToken"]).get_caller_identity()["Arn"]

    token = again["Token"]
    assert f"plain{suffix}" in assumed(who, Logins={"cognito-identity.amazonaws.com": token})
    assert error(assumed, identity_id=other,
                 Logins={"cognito-identity.amazonaws.com": token}) == "NotAuthorizedException"
    for email, expected in [(f"boss{address()}", "admin"), (address(), "plain")]:
        name = confirmed_user(idp, user_pool, email=email)
        logins = {provider: sign_in(idp, c, name)["AuthenticationResult"]["IdToken"]}
        signed = identity.get_id(IdentityPoolId=pool, Logins=logins)["IdentityId"]
        assert f"{expected}{suffix}" in assumed(signed, Logins=logins)
    identity.unlink_identity(IdentityId=signed, Logins=logins, LoginsToRemove=[provider])
    assert identity.describe_identity(IdentityId=signed)["Logins"] == []

    anonymous = identity.get_id(IdentityPoolId=pool)["IdentityId"]
    classic = identity.get_open_id_token(IdentityId=anonymous)["Token"]
    sts = client(mcle, "sts")
    out = sts.assume_role_with_web_identity(RoleArn=guest, RoleSessionName="classic", WebIdentityToken=classic)
    assert out["Credentials"]["AccessKeyId"]

    identity.merge_developer_identities(SourceUserIdentifier="u2", DestinationUserIdentifier="u1",
                                        DeveloperProviderName="login.me", IdentityPoolId=pool)
    found = identity.lookup_developer_identity(IdentityPoolId=pool, IdentityId=who, MaxResults=10)
    assert sorted(found["DeveloperUserIdentifierList"]) == ["u1", "u2"]
    identity.unlink_developer_identity(IdentityId=who, IdentityPoolId=pool, DeveloperProviderName="login.me",
                                       DeveloperUserIdentifier="u2")
    listed = [i["IdentityId"] for i in identity.list_identities(IdentityPoolId=pool, MaxResults=60)["Identities"]]
    assert who in listed and other not in listed
    assert identity.delete_identities(IdentityIdsToDelete=[anonymous])["UnprocessedIdentityIds"] == []
    assert error(identity.describe_identity, IdentityId=anonymous) == "ResourceNotFoundException"

    pool_arn = f"arn:aws:cognito-identity:{REGION}:{ACCOUNT}:identitypool/{pool}"
    identity.tag_resource(ResourceArn=pool_arn, Tags={"a": "1"})
    assert identity.list_tags_for_resource(ResourceArn=pool_arn)["Tags"] == {"a": "1"}
    identity.untag_resource(ResourceArn=pool_arn, TagKeys=["a"])
    identity.set_principal_tag_attribute_map(IdentityPoolId=pool, IdentityProviderName=provider, UseDefaults=True)
    assert identity.get_principal_tag_attribute_map(IdentityPoolId=pool,
                                                    IdentityProviderName=provider)["UseDefaults"]


def test_new_operations_are_authorized(url):
    root = client(url)
    pool_id, _ = make_pool(root)
    nobody = client(url, **user(url, ["s3:ListAllMyBuckets"], ["*"]))
    assert error(nobody.list_identity_providers, UserPoolId=pool_id) == "AccessDeniedException"
    allowed = client(url, **user(url, ["cognito-idp:ListIdentityProviders"],
                                 [arn("cognito-idp", f"userpool/{pool_id}")]))
    assert allowed.list_identity_providers(UserPoolId=pool_id)["Providers"] == []
    identity = client(url, "cognito-identity")
    pool = identity.create_identity_pool(IdentityPoolName="a", AllowUnauthenticatedIdentities=True)["IdentityPoolId"]
    denied = client(url, "cognito-identity", **user(url, ["s3:ListAllMyBuckets"], ["*"]))
    assert error(denied.list_identities, IdentityPoolId=pool, MaxResults=5) in ("AccessDenied", "AccessDeniedException")
    lister = client(url, "cognito-identity", **user(
        url, ["cognito-identity:ListIdentities"],
        [f"arn:aws:cognito-identity:{REGION}:{ACCOUNT}:identitypool/{pool}"]))
    assert lister.list_identities(IdentityPoolId=pool, MaxResults=5)["Identities"] == []
