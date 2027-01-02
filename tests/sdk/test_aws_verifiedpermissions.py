# verifies(L2): aws/verifiedpermissions: CreatePolicyStore, GetPolicyStore, ListPolicyStores, UpdatePolicyStore, DeletePolicyStore
# verifies(L2): aws/verifiedpermissions: TagResource, UntagResource, ListTagsForResource, PutSchema, GetSchema
# verifies(L2): aws/verifiedpermissions: CreatePolicy, GetPolicy, BatchGetPolicy, ListPolicies, UpdatePolicy, DeletePolicy
# verifies(L2): aws/verifiedpermissions: CreatePolicyTemplate, GetPolicyTemplate, ListPolicyTemplates
# verifies(L2): aws/verifiedpermissions: UpdatePolicyTemplate, DeletePolicyTemplate, IsAuthorized, BatchIsAuthorized
"""Amazon Verified Permissions over boto3."""
import json

import pytest
from botocore.exceptions import ClientError

from test_aws_iam_resources import client

SCHEMA = json.dumps({"App": {
    "entityTypes": {"User": {"memberOfTypes": ["Group"]}, "Group": {}, "Photo": {}},
    "actions": {"read": {}, "view": {"memberOf": [{"id": "read"}]}},
}})


def uid(kind, name):
    return {"entityType": f"App::{kind}", "entityId": name}


def action(name):
    return {"actionType": "App::Action", "actionId": name}


def static(statement):
    return {"static": {"statement": statement}}


def code(error):
    return error.value.response["Error"]["Code"]


def test_policies_decide_requests(mcle):
    avp = client(mcle, "verifiedpermissions")
    store = avp.create_policy_store(validationSettings={"mode": "STRICT"})["policyStoreId"]
    with pytest.raises(ClientError) as e:
        avp.create_policy(policyStoreId=store, definition=static("permit(principal, action, resource);"))
    assert code(e) == "ValidationException"
    assert avp.put_schema(policyStoreId=store, definition={"cedarJson": SCHEMA})["namespaces"] == ["App"]
    assert json.loads(avp.get_schema(policyStoreId=store)["schema"]) == json.loads(SCHEMA)

    permit = avp.create_policy(policyStoreId=store, definition=static(
        'permit(principal in App::Group::"staff", action in App::Action::"read", resource) '
        "when { context.mfa };"))
    assert permit["effect"] == "Permit" and permit["principal"] == uid("Group", "staff")
    template = avp.create_policy_template(
        policyStoreId=store, statement="forbid(principal == ?principal, action, resource);"
    )["policyTemplateId"]
    banned = avp.create_policy(policyStoreId=store, definition={"templateLinked": {
        "policyTemplateId": template, "principal": uid("User", "bob")}})["policyId"]
    for bad in ['permit(principal, action == App::Action::"write", resource);',
                'permit(principal, action, resource) when { ip("1.2.3.4").isIpv4() };']:
        with pytest.raises(ClientError) as e:
            avp.create_policy(policyStoreId=store, definition=static(bad))
        assert code(e) == "ValidationException"

    def ask(user, mfa=True, groups=("staff",)):
        entities = [{"identifier": uid("User", user), "parents": [uid("Group", g) for g in groups]}]
        return avp.is_authorized(
            policyStoreId=store, principal=uid("User", user), action=action("view"),
            resource=uid("Photo", "1"), context={"contextMap": {"mfa": {"boolean": mfa}}},
            entities={"entityList": entities})

    allowed = ask("alice")
    assert allowed["decision"] == "ALLOW"
    assert allowed["determiningPolicies"] == [{"policyId": permit["policyId"]}]
    assert ask("alice", mfa=False)["decision"] == "DENY"
    assert ask("alice", groups=())["decision"] == "DENY"
    refused = ask("bob")
    assert refused["decision"] == "DENY" and refused["determiningPolicies"] == [{"policyId": banned}]
    no_context = avp.is_authorized(
        policyStoreId=store, principal=uid("User", "a"), action=action("view"), resource=uid("Photo", "1"),
        entities={"cedarJson": json.dumps([{"uid": {"type": "App::User", "id": "a"}, "attrs": {},
                                            "parents": [{"type": "App::Group", "id": "staff"}]}])})
    assert no_context["decision"] == "DENY" and len(no_context["errors"]) == 1
    batch = avp.batch_is_authorized(policyStoreId=store, requests=[
        {"principal": uid("User", u), "action": action("view"), "resource": uid("Photo", "1")}
        for u in ("a", "bob")])["results"]
    assert [r["decision"] for r in batch] == ["DENY", "DENY"]

    # The template's policies follow it, and go with it.
    avp.update_policy_template(policyStoreId=store, policyTemplateId=template,
                               statement="forbid(principal == ?principal, action, resource) when { false };")
    assert ask("bob")["decision"] == "ALLOW"
    assert avp.get_policy_template(policyStoreId=store, policyTemplateId=template)["statement"].endswith("false };")
    assert len(avp.list_policy_templates(policyStoreId=store)["policyTemplates"]) == 1
    assert len(avp.list_policies(policyStoreId=store, filter={"policyType": "TEMPLATE_LINKED"})["policies"]) == 1
    avp.delete_policy_template(policyStoreId=store, policyTemplateId=template)
    assert [p["policyId"] for p in avp.list_policies(policyStoreId=store)["policies"]] == [permit["policyId"]]

    avp.update_policy(policyStoreId=store, policyId=permit["policyId"], definition=static(
        'permit(principal in App::Group::"staff", action, resource);'))
    assert ask("alice", mfa=False)["decision"] == "ALLOW"
    got = avp.get_policy(policyStoreId=store, policyId=permit["policyId"])
    assert "actions" not in got and got["definition"]["static"]["statement"].endswith("resource);")
    both = avp.batch_get_policy(requests=[{"policyStoreId": store, "policyId": permit["policyId"]},
                                          {"policyStoreId": store, "policyId": "nope"}])
    assert len(both["results"]) == 1 and both["errors"][0]["code"] == "POLICY_NOT_FOUND"
    avp.delete_policy(policyStoreId=store, policyId=permit["policyId"])
    assert ask("alice")["decision"] == "DENY"


def test_policy_stores(mcle):
    avp = client(mcle, "verifiedpermissions")
    made = avp.create_policy_store(validationSettings={"mode": "OFF"}, description="d",
                                   deletionProtection="ENABLED", tags={"a": "1"}, clientToken="t" * 12)
    store = made["policyStoreId"]
    again = avp.create_policy_store(validationSettings={"mode": "OFF"}, description="d",
                                    deletionProtection="ENABLED", tags={"a": "1"}, clientToken="t" * 12)
    assert again["policyStoreId"] == store
    assert store in [s["policyStoreId"] for s in avp.list_policy_stores(maxResults=50)["policyStores"]]
    avp.tag_resource(resourceArn=made["arn"], tags={"b": "2"})
    avp.untag_resource(resourceArn=made["arn"], tagKeys=["a"])
    assert avp.list_tags_for_resource(resourceArn=made["arn"])["tags"] == {"b": "2"}
    with pytest.raises(ClientError) as e:
        avp.delete_policy_store(policyStoreId=store)
    assert code(e) == "InvalidStateException"
    avp.update_policy_store(policyStoreId=store, validationSettings={"mode": "OFF"},
                            deletionProtection="DISABLED")
    assert avp.get_policy_store(policyStoreId=store)["deletionProtection"] == "DISABLED"
    avp.delete_policy_store(policyStoreId=store)
    with pytest.raises(ClientError) as e:
        avp.get_policy_store(policyStoreId=store)
    assert code(e) == "ResourceNotFoundException"


# verifies(L2): aws/verifiedpermissions: CreateIdentitySource, GetIdentitySource, ListIdentitySources
# verifies(L2): aws/verifiedpermissions: UpdateIdentitySource, DeleteIdentitySource, IsAuthorizedWithToken
# verifies(L2): aws/verifiedpermissions: BatchIsAuthorizedWithToken
def test_identity_source_and_tokens(mcle):
    avp = client(mcle, "verifiedpermissions")
    cognito = client(mcle, "cognito-idp")
    pool = cognito.create_user_pool(PoolName="avp")["UserPool"]
    app = cognito.create_user_pool_client(
        UserPoolId=pool["Id"], ClientName="web",
        ExplicitAuthFlows=["ALLOW_USER_PASSWORD_AUTH"])["UserPoolClient"]["ClientId"]
    cognito.admin_create_user(UserPoolId=pool["Id"], Username="ana", MessageAction="SUPPRESS")
    cognito.admin_set_user_password(UserPoolId=pool["Id"], Username="ana", Password="Passw0rd!x", Permanent=True)
    cognito.create_group(UserPoolId=pool["Id"], GroupName="editors")
    cognito.admin_add_user_to_group(UserPoolId=pool["Id"], Username="ana", GroupName="editors")
    tokens = cognito.initiate_auth(ClientId=app, AuthFlow="USER_PASSWORD_AUTH",
                                   AuthParameters={"USERNAME": "ana", "PASSWORD": "Passw0rd!x"})
    tokens = tokens["AuthenticationResult"]

    store = avp.create_policy_store(validationSettings={"mode": "OFF"})["policyStoreId"]
    configuration = {"cognitoUserPoolConfiguration": {
        "userPoolArn": pool["Arn"], "clientIds": [app],
        "groupConfiguration": {"groupEntityType": "App::Group"}}}
    source = avp.create_identity_source(policyStoreId=store, configuration=configuration,
                                        principalEntityType="App::User")["identitySourceId"]
    got = avp.get_identity_source(policyStoreId=store, identitySourceId=source)
    assert got["configuration"]["cognitoUserPoolConfiguration"]["clientIds"] == [app]
    assert [s["identitySourceId"] for s in avp.list_identity_sources(policyStoreId=store)["identitySources"]] == [source]
    avp.create_policy(policyStoreId=store, definition=static(
        f'permit(principal in App::Group::"{pool["Id"]}|editors", action, resource) '
        'when { context has token };'))

    def ask(**given):
        return avp.is_authorized_with_token(policyStoreId=store, action=action("view"),
                                            resource=uid("Photo", "p"), **given)

    out = ask(accessToken=tokens["AccessToken"], identityToken=tokens["IdToken"])
    assert out["decision"] == "ALLOW" and out["principal"]["entityType"] == "App::User"
    assert out["principal"]["entityId"].startswith(pool["Id"] + "|")
    # Without the access token there is no context.token.
    assert ask(identityToken=tokens["IdToken"])["decision"] == "DENY"
    with pytest.raises(ClientError) as e:
        ask(identityToken=tokens["AccessToken"])
    assert e.value.response["Error"]["Code"] == "ValidationException"
    batch = avp.batch_is_authorized_with_token(
        policyStoreId=store, accessToken=tokens["AccessToken"],
        requests=[{"action": action("view"), "resource": uid("Photo", "p")}])
    assert [r["decision"] for r in batch["results"]] == ["ALLOW"]

    configuration["cognitoUserPoolConfiguration"]["clientIds"] = ["other"]
    avp.update_identity_source(policyStoreId=store, identitySourceId=source, updateConfiguration=configuration)
    with pytest.raises(ClientError):
        ask(accessToken=tokens["AccessToken"])
    avp.delete_identity_source(policyStoreId=store, identitySourceId=source)
    assert avp.list_identity_sources(policyStoreId=store)["identitySources"] == []


# verifies(L2): aws/verifiedpermissions: CreatePolicyStoreAlias, GetPolicyStoreAlias
# verifies(L2): aws/verifiedpermissions: ListPolicyStoreAliases, DeletePolicyStoreAlias
def test_policy_store_aliases(mcle):
    avp = client(mcle, "verifiedpermissions")
    store = avp.create_policy_store(validationSettings={"mode": "OFF"})["policyStoreId"]
    name = f"policy-store-alias/{store}"
    avp.create_policy_store_alias(aliasName=name, policyStoreId=store)
    avp.create_policy_store_alias(aliasName=name, policyStoreId=store)
    assert avp.get_policy_store(policyStoreId=name)["policyStoreId"] == store
    assert avp.get_policy_store_alias(aliasName=name)["state"] == "Active"
    listed = avp.list_policy_store_aliases(filter={"policyStoreId": store})["policyStoreAliases"]
    assert [a["aliasName"] for a in listed] == [name]
    avp.delete_policy_store_alias(aliasName=name)
    assert avp.get_policy_store_alias(aliasName=name)["state"] == "PendingDeletion"
    with pytest.raises(ClientError) as e:
        avp.get_policy_store(policyStoreId=name)
    assert e.value.response["Error"]["Code"] == "ResourceNotFoundException"
    avp.delete_policy_store_alias(aliasName=name, deletionMode="HardDelete")
    assert avp.list_policy_store_aliases(filter={"policyStoreId": store})["policyStoreAliases"] == []
