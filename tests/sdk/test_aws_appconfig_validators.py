# verifies(L2): aws/appconfig: ValidateConfiguration
"""AppConfig validators over boto3."""
import io
import json
import zipfile

import boto3
import pytest
from botocore.exceptions import ClientError


def client(mcle, service):
    return boto3.client(service, endpoint_url=mcle, region_name="us-east-1",
                        aws_access_key_id="test", aws_secret_access_key="test")


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def function(mcle, name):
    """A validator that fails on content containing "bad"."""
    source = ("import base64\n"
              "def handler(event, context):\n"
              "    if b'bad' in base64.b64decode(event['content']):\n"
              "        raise ValueError('bad configuration')\n")
    package = io.BytesIO()
    with zipfile.ZipFile(package, "w") as z:
        z.writestr("index.py", source)
    trust = {"Version": "2012-10-17", "Statement": [
        {"Effect": "Allow", "Principal": {"Service": "lambda.amazonaws.com"}, "Action": "sts:AssumeRole"}]}
    role = client(mcle, "iam").create_role(RoleName=name, AssumeRolePolicyDocument=json.dumps(trust))["Role"]["Arn"]
    return client(mcle, "lambda").create_function(
        FunctionName=name, Runtime="python3.12", Role=role, Handler="index.handler",
        Code={"ZipFile": package.getvalue()})["FunctionArn"]


def test_validators_run(mcle):
    appconfig = client(mcle, "appconfig")
    app = appconfig.create_application(Name="validated")["Id"]
    environment = appconfig.create_environment(ApplicationId=app, Name="test")["Id"]
    strategy = "AppConfig.AllAtOnce"
    schema = {"type": "object", "required": ["name"], "properties": {"name": {"type": "string"}}}
    assert code(appconfig.create_configuration_profile, ApplicationId=app, Name="p", LocationUri="hosted",
                Validators=[{"Type": "JSON_SCHEMA", "Content": json.dumps({"pattern": "a"})}]) == "BadRequestException"
    profile = appconfig.create_configuration_profile(
        ApplicationId=app, Name="settings", LocationUri="hosted",
        Validators=[{"Type": "JSON_SCHEMA", "Content": json.dumps(schema)},
                    {"Type": "LAMBDA", "Content": function(mcle, "appconfig-validator")}])["Id"]

    def put(document):
        return appconfig.create_hosted_configuration_version(
            ApplicationId=app, ConfigurationProfileId=profile, ContentType="application/json",
            Content=json.dumps(document).encode())["VersionNumber"]

    assert code(put, document={"name": 1}) == "BadRequestException"
    good, bad = put({"name": "fine"}), put({"name": "bad"})
    appconfig.validate_configuration(ApplicationId=app, ConfigurationProfileId=profile,
                                     ConfigurationVersion=str(good))
    assert code(appconfig.validate_configuration, ApplicationId=app, ConfigurationProfileId=profile,
                ConfigurationVersion=str(bad)) == "BadRequestException"

    def deploy(version):
        return appconfig.start_deployment(
            ApplicationId=app, EnvironmentId=environment, ConfigurationProfileId=profile,
            ConfigurationVersion=str(version), DeploymentStrategyId=strategy)

    assert code(deploy, version=bad) == "BadRequestException"
    assert deploy(good)["State"] == "COMPLETE"
    client(mcle, "lambda").delete_function(FunctionName="appconfig-validator")
