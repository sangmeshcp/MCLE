# verifies(L2): aws/organizations: RegisterDelegatedAdministrator, DeregisterDelegatedAdministrator, ListDelegatedAdministrators, ListDelegatedServicesForAccount
# verifies(L2): aws/cognito-idp: DeleteUserAttributes, GetTokensFromRefreshToken
import contextlib
import uuid

from conftest import start
from test_aws_apigatewayv2 import client, code


def test_delegated_administrators():
    with contextlib.contextmanager(start)() as url:
        org = client(url, "organizations")
        master = org.create_organization()["Organization"]["MasterAccountId"]
        account = org.create_account(Email="a@example.com", AccountName="a")["CreateAccountStatus"]["AccountId"]
        at = dict(AccountId=account, ServicePrincipal="config.amazonaws.com")
        assert code(lambda: org.register_delegated_administrator(**{**at, "AccountId": master})) == "ConstraintViolationException"
        org.register_delegated_administrator(**at)
        assert code(lambda: org.register_delegated_administrator(**at)) == "AccountAlreadyRegisteredException"
        assert [a["Id"] for a in org.list_delegated_administrators()["DelegatedAdministrators"]] == [account]
        assert org.list_delegated_administrators(ServicePrincipal="guardduty.amazonaws.com")["DelegatedAdministrators"] == []
        assert [s["ServicePrincipal"] for s in org.list_delegated_services_for_account(AccountId=account)["DelegatedServices"]] == ["config.amazonaws.com"]
        assert code(lambda: org.remove_account_from_organization(AccountId=account)) == "ConstraintViolationException"
        org.deregister_delegated_administrator(**at)
        assert code(lambda: org.deregister_delegated_administrator(**at)) == "AccountNotRegisteredException"
        org.remove_account_from_organization(AccountId=account)


def test_user_attributes_and_refresh(mcle):
    idp = client(mcle, "cognito-idp")
    pool = idp.create_user_pool(PoolName=f"p-{uuid.uuid4().hex[:6]}")["UserPool"]["Id"]
    app = idp.create_user_pool_client(UserPoolId=pool, ClientName="c", GenerateSecret=False,
                                      ExplicitAuthFlows=["ALLOW_USER_PASSWORD_AUTH", "ALLOW_REFRESH_TOKEN_AUTH"])["UserPoolClient"]["ClientId"]
    idp.admin_create_user(UserPoolId=pool, Username="u", MessageAction="SUPPRESS",
                          UserAttributes=[{"Name": "nickname", "Value": "n"}])
    idp.admin_set_user_password(UserPoolId=pool, Username="u", Password="Passw0rd!Passw0rd", Permanent=True)
    tokens = idp.initiate_auth(ClientId=app, AuthFlow="USER_PASSWORD_AUTH",
                               AuthParameters={"USERNAME": "u", "PASSWORD": "Passw0rd!Passw0rd"})["AuthenticationResult"]
    access = tokens["AccessToken"]
    idp.delete_user_attributes(AccessToken=access, UserAttributeNames=["nickname"])
    assert "nickname" not in [a["Name"] for a in idp.get_user(AccessToken=access)["UserAttributes"]]
    assert code(lambda: idp.delete_user_attributes(AccessToken=access, UserAttributeNames=["sub"])) == "InvalidParameterException"
    new = idp.get_tokens_from_refresh_token(ClientId=app, RefreshToken=tokens["RefreshToken"])["AuthenticationResult"]
    assert new["AccessToken"] != access
    assert code(lambda: idp.get_tokens_from_refresh_token(ClientId=app, RefreshToken="nope")) == "NotAuthorizedException"
    idp.delete_user_pool(UserPoolId=pool)
