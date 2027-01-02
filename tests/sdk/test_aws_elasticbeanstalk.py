# verifies(L2): aws/elasticbeanstalk: CreateApplication, DescribeApplications, UpdateApplication
# verifies(L2): aws/elasticbeanstalk: DeleteApplication, CreateApplicationVersion, DescribeApplicationVersions
# verifies(L2): aws/elasticbeanstalk: UpdateApplicationVersion, DeleteApplicationVersion
# verifies(L2): aws/elasticbeanstalk: CreateConfigurationTemplate, UpdateConfigurationTemplate
# verifies(L2): aws/elasticbeanstalk: DeleteConfigurationTemplate, DescribeConfigurationSettings
# verifies(L2): aws/elasticbeanstalk: DeleteEnvironmentConfiguration, CreateEnvironment, DescribeEnvironments
# verifies(L2): aws/elasticbeanstalk: UpdateEnvironment, TerminateEnvironment, DescribeEnvironmentResources
# verifies(L2): aws/elasticbeanstalk: DescribeEvents, ListTagsForResource, UpdateTagsForResource
"""Elastic Beanstalk records over boto3."""
import pytest
from botocore.exceptions import ClientError

from test_aws_iam_resources import client

STACK = "64bit Amazon Linux 2023 v4.0.0 running Python 3.11"


def fails(code, call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    assert e.value.response["Error"]["Code"] == code


def option(value):
    return {"Namespace": "aws:elasticbeanstalk:application:environment", "OptionName": "STAGE", "Value": value}


def test_application_to_terminated_environment(mcle):
    eb = client(mcle, "elasticbeanstalk")
    app = eb.create_application(ApplicationName="shop", Tags=[{"Key": "team", "Value": "a"}])["Application"]
    fails("InvalidParameterValue", eb.create_application, ApplicationName="shop")
    eb.update_application(ApplicationName="shop", Description="d")
    eb.create_application_version(ApplicationName="shop", VersionLabel="v1",
                                  SourceBundle={"S3Bucket": "b", "S3Key": "app.zip"})
    eb.update_application_version(ApplicationName="shop", VersionLabel="v1", Description="first")
    assert eb.describe_application_versions(ApplicationName="shop")["ApplicationVersions"][0]["Description"] == "first"

    eb.create_configuration_template(ApplicationName="shop", TemplateName="base", SolutionStackName=STACK,
                                     OptionSettings=[option("a")])
    eb.update_configuration_template(ApplicationName="shop", TemplateName="base", OptionSettings=[option("b")])
    settings = eb.describe_configuration_settings(ApplicationName="shop", TemplateName="base")
    assert [o["Value"] for o in settings["ConfigurationSettings"][0]["OptionSettings"]] == ["b"]
    assert eb.describe_applications()["Applications"][0]["ConfigurationTemplates"] == ["base"]

    env = eb.create_environment(ApplicationName="shop", EnvironmentName="shop-test", TemplateName="base",
                                VersionLabel="v1")
    assert env["Status"] == "Ready" and env["Health"] == "Grey" and env["SolutionStackName"] == STACK
    assert "CNAME" not in env
    eb.update_environment(EnvironmentName="shop-test", OptionSettings=[option("c")])
    settings = eb.describe_configuration_settings(ApplicationName="shop", EnvironmentName="shop-test")
    assert settings["ConfigurationSettings"][0]["OptionSettings"][0]["Value"] == "c"
    assert eb.describe_environment_resources(EnvironmentId=env["EnvironmentId"])["EnvironmentResources"]["Instances"] == []
    assert eb.describe_events(ApplicationName="shop")["Events"] == []
    eb.delete_environment_configuration(ApplicationName="shop", EnvironmentName="shop-test")

    arn = env["EnvironmentArn"]
    eb.update_tags_for_resource(ResourceArn=arn, TagsToAdd=[{"Key": "k", "Value": "v"}])
    assert eb.list_tags_for_resource(ResourceArn=arn)["ResourceTags"] == [{"Key": "k", "Value": "v"}]
    eb.update_tags_for_resource(ResourceArn=app["ApplicationArn"], TagsToRemove=["team"])
    assert eb.list_tags_for_resource(ResourceArn=app["ApplicationArn"])["ResourceTags"] == []

    fails("OperationInProgressFailure", eb.delete_application, ApplicationName="shop")
    fails("OperationInProgressFailure", eb.delete_application_version, ApplicationName="shop", VersionLabel="v1")
    assert eb.terminate_environment(EnvironmentName="shop-test")["Status"] == "Terminated"
    assert eb.describe_environments(IncludeDeleted=False)["Environments"] == []
    eb.delete_application_version(ApplicationName="shop", VersionLabel="v1")
    eb.delete_configuration_template(ApplicationName="shop", TemplateName="base")
    eb.delete_application(ApplicationName="shop")
    assert eb.describe_applications()["Applications"] == []
