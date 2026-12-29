# verifies(L2): aws/appconfig: CreateExtension, GetExtension, ListExtensions, UpdateExtension, DeleteExtension
# verifies(L2): aws/appconfig: CreateExtensionAssociation, GetExtensionAssociation, ListExtensionAssociations
# verifies(L2): aws/appconfig: UpdateExtensionAssociation, DeleteExtensionAssociation
import json
import uuid

from test_aws_apigatewayv2 import function
from test_aws_cognito import client, error, url  # noqa: F401
from test_aws_iam_resources import ACCOUNT, user

EXTENSION = """
import base64

def handler(event, context):
    if event["Type"] == "PreCreateHostedConfigurationVersion":
        text = base64.b64decode(event["Content"]).decode()
        if "forbidden" in text:
            return {"Error": "BadRequestError", "Message": "not allowed here"}
        return {"Content": base64.b64encode((text + " checked").encode()).decode()}
    return {}
"""


def test_extensions_run_at_their_action_points(mcle):
    appconfig, lam, iam = client(mcle, "appconfig"), client(mcle, "lambda"), client(mcle, "iam")
    name = f"x{uuid.uuid4().hex[:8]}"
    fn = function(lam, EXTENSION)
    fn_arn = lam.get_function(FunctionName=fn)["Configuration"]["FunctionArn"]
    trust = {"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "sts:AssumeRole",
                                                     "Principal": {"Service": "appconfig.amazonaws.com"}}]}
    role = iam.create_role(RoleName=name, AssumeRolePolicyDocument=json.dumps(trust))["Role"]["Arn"]
    iam.put_role_policy(RoleName=name, PolicyName="p", PolicyDocument=json.dumps(
        {"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "lambda:InvokeFunction",
                                                 "Resource": "*"}]}))
    action = [{"Name": "check", "Uri": fn_arn, "RoleArn": role}]
    made = appconfig.create_extension(Name=name, Actions={"PRE_CREATE_HOSTED_CONFIGURATION_VERSION": action})
    assert made["VersionNumber"] == 1
    assert error(appconfig.create_extension, Name=name, Actions=made["Actions"]) == "ConflictException"
    assert appconfig.get_extension(ExtensionIdentifier=name)["Id"] == made["Id"]
    assert made["Id"] in [e["Id"] for e in appconfig.list_extensions()["Items"]]
    appconfig.tag_resource(ResourceArn=made["Arn"], Tags={"a": "1"})
    assert appconfig.list_tags_for_resource(ResourceArn=made["Arn"])["Tags"] == {"a": "1"}
    appconfig.untag_resource(ResourceArn=made["Arn"], TagKeys=["a"])
    appconfig.update_extension(ExtensionIdentifier=made["Id"], Description="d")
    assert appconfig.get_extension(ExtensionIdentifier=made["Arn"])["Description"] == "d"

    app = appconfig.create_application(Name=name)["Id"]
    profile = appconfig.create_configuration_profile(ApplicationId=app, Name="p", LocationUri="hosted")["Id"]
    app_arn = f"arn:aws:appconfig:us-east-1:{ACCOUNT}:application/{app}"
    linked = appconfig.create_extension_association(ExtensionIdentifier=name, ResourceIdentifier=app_arn)
    assert appconfig.get_extension_association(ExtensionAssociationId=linked["Id"])["ResourceArn"] == app_arn
    listed = appconfig.list_extension_associations(ResourceIdentifier=app_arn)["Items"]
    assert [a["Id"] for a in listed] == [linked["Id"]]

    def version(text):
        return appconfig.create_hosted_configuration_version(
            ApplicationId=app, ConfigurationProfileId=profile, Content=text.encode(), ContentType="text/plain")

    assert version("hello")["Content"].read() == b"hello checked"
    assert error(version, text="forbidden") == "BadRequestException"
    assert error(appconfig.delete_extension, ExtensionIdentifier=name) == "BadRequestException"
    appconfig.update_extension_association(ExtensionAssociationId=linked["Id"], Parameters={"k": "v"})
    appconfig.delete_extension_association(ExtensionAssociationId=linked["Id"])
    assert version("plain")["Content"].read() == b"plain"
    appconfig.delete_extension(ExtensionIdentifier=name)
    assert error(appconfig.get_extension, ExtensionIdentifier=name) == "ResourceNotFoundException"
    assert error(appconfig.create_extension, Name=name + "s", Actions={
        "ON_DEPLOYMENT_START": [{"Name": "q", "Uri": f"arn:aws:sqs:us-east-1:{ACCOUNT}:q", "RoleArn": role}]
    }) == "BadRequestException"
    lam.delete_function(FunctionName=fn)


def test_extension_roles_and_operations_are_authorized(url):
    nobody = client(url, "appconfig", **user(url, ["s3:ListAllMyBuckets"], ["*"]))
    assert error(nobody.list_extensions) == "AccessDeniedException"
    writer = client(url, "appconfig", **user(url, ["appconfig:CreateExtension"], ["*"]))
    action = [{"Name": "a", "Uri": f"arn:aws:lambda:us-east-1:{ACCOUNT}:function:f",
               "RoleArn": f"arn:aws:iam::{ACCOUNT}:role/r"}]
    assert error(writer.create_extension, Name="n", Actions={"ON_DEPLOYMENT_START": action}) in (
        "AccessDenied", "AccessDeniedException")
