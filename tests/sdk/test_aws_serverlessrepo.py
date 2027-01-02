# verifies(L2): aws/serverlessrepo: CreateApplication, CreateApplicationVersion, GetApplication
# verifies(L2): aws/serverlessrepo: UpdateApplication, DeleteApplication, ListApplications
# verifies(L2): aws/serverlessrepo: ListApplicationVersions, CreateCloudFormationTemplate
# verifies(L2): aws/serverlessrepo: GetCloudFormationTemplate, CreateCloudFormationChangeSet, Document
"""Serverless Application Repository over boto3, deployed with CloudFormation."""
import urllib.request

import pytest
from botocore.exceptions import ClientError

from test_aws_iam_resources import client

TEMPLATE = """
Parameters:
  Name:
    Type: String
    Default: sar-queue
    Description: The queue's name
Resources:
  Queue:
    Type: AWS::SQS::Queue
    Properties:
      QueueName: !Ref Name
Outputs:
  Url:
    Value: !Ref Queue
"""


def fails(code, call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    assert e.value.response["Error"]["Code"] == code


def test_publish_and_deploy(mcle):
    sar, cfn = client(mcle, "serverlessrepo"), client(mcle, "cloudformation")
    app = sar.create_application(Name="queue-app", Author="me", Description="a queue",
                                 SemanticVersion="1.0.0", TemplateBody=TEMPLATE, ReadmeBody="# Queue")
    app_id = app["ApplicationId"]
    assert app["Version"]["ParameterDefinitions"] == [{
        "Name": "Name", "Type": "String", "DefaultValue": "sar-queue", "Description": "The queue's name",
        "ReferencedByResources": ["Queue"]}]
    assert urllib.request.urlopen(app["ReadmeUrl"]).read() == b"# Queue"
    assert urllib.request.urlopen(app["Version"]["TemplateUrl"]).read().decode() == TEMPLATE
    fails("ConflictException", sar.create_application, Name="queue-app", Author="me", Description="d")

    sar.create_application_version(ApplicationId=app_id, SemanticVersion="1.10.0", TemplateBody=TEMPLATE)
    sar.create_application_version(ApplicationId=app_id, SemanticVersion="1.9.0", TemplateBody=TEMPLATE)
    fails("BadRequestException", sar.create_application_version,
          ApplicationId=app_id, SemanticVersion="one", TemplateBody=TEMPLATE)
    assert sar.get_application(ApplicationId=app_id)["Version"]["SemanticVersion"] == "1.10.0"
    versions = sar.list_application_versions(ApplicationId=app_id, MaxItems=2)
    assert len(versions["Versions"]) == 2 and versions["NextToken"]
    assert sar.update_application(ApplicationId=app_id, Description="new")["Description"] == "new"
    assert [a["Name"] for a in sar.list_applications()["Applications"]] == ["queue-app"]

    template = sar.create_cloud_formation_template(ApplicationId=app_id, SemanticVersion="1.9.0")
    assert template["Status"] == "ACTIVE"
    got = sar.get_cloud_formation_template(ApplicationId=app_id, TemplateId=template["TemplateId"])
    assert got["SemanticVersion"] == "1.9.0"

    change = sar.create_cloud_formation_change_set(
        ApplicationId=app_id, StackName="demo", ParameterOverrides=[{"Name": "Name", "Value": "deployed"}])
    cfn.execute_change_set(ChangeSetName=change["ChangeSetId"])
    cfn.get_waiter("stack_create_complete").wait(StackName="serverlessrepo-demo", WaiterConfig={"Delay": 1})
    stack = cfn.describe_stacks(StackName="serverlessrepo-demo")["Stacks"][0]
    assert stack["Outputs"][0]["OutputValue"].endswith("/deployed")
    assert {"Key": "serverlessrepo:semanticVersion", "Value": "1.10.0"} in stack["Tags"]
    cfn.delete_stack(StackName="serverlessrepo-demo")

    sar.delete_application(ApplicationId=app_id)
    fails("NotFoundException", sar.get_application, ApplicationId=app_id)


def test_capabilities_are_acknowledged(mcle):
    sar = client(mcle, "serverlessrepo")
    role = """
Resources:
  Role:
    Type: AWS::IAM::Role
    Properties:
      AssumeRolePolicyDocument: {Version: '2012-10-17', Statement: []}
"""
    app = sar.create_application(Name="role-app", Author="me", Description="a role",
                                 SemanticVersion="0.1.0", TemplateBody=role)
    assert app["Version"]["RequiredCapabilities"] == ["CAPABILITY_IAM"]
    fails("BadRequestException", sar.create_cloud_formation_change_set,
          ApplicationId=app["ApplicationId"], StackName="r")
    sar.create_cloud_formation_change_set(
        ApplicationId=app["ApplicationId"], StackName="r", Capabilities=["CAPABILITY_IAM"])
    sar.delete_application(ApplicationId=app["ApplicationId"])
