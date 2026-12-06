# verifies(L2): aws/appconfig: CreateApplication, GetApplication, UpdateApplication, DeleteApplication, ListApplications
# verifies(L2): aws/appconfig: CreateEnvironment, GetEnvironment, UpdateEnvironment, DeleteEnvironment, ListEnvironments
# verifies(L2): aws/appconfig: CreateConfigurationProfile, GetConfigurationProfile, UpdateConfigurationProfile, DeleteConfigurationProfile, ListConfigurationProfiles
# verifies(L2): aws/appconfig: CreateHostedConfigurationVersion, GetHostedConfigurationVersion, DeleteHostedConfigurationVersion, ListHostedConfigurationVersions
# verifies(L2): aws/appconfig: CreateDeploymentStrategy, GetDeploymentStrategy, UpdateDeploymentStrategy, DeleteDeploymentStrategy, ListDeploymentStrategies
# verifies(L2): aws/appconfig: StartDeployment, GetDeployment, StopDeployment, ListDeployments
# verifies(L2): aws/appconfig: TagResource, UntagResource, ListTagsForResource
# verifies(L2): aws/appconfigdata: StartConfigurationSession, GetLatestConfiguration
import json

import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def clients(sandbox):
    url, sb = sandbox
    kw = dict(endpoint_url=url, region_name="us-east-1",
              aws_access_key_id=sb["access_key"], aws_secret_access_key="x")
    account = boto3.client("sts", **kw).get_caller_identity()["Account"]
    return (boto3.client("appconfig", **kw), boto3.client("appconfigdata", **kw),
            boto3.client("ssm", **kw), account)


def code(fn, **kw):
    with pytest.raises(ClientError) as e:
        fn(**kw)
    return e.value.response["Error"]["Code"]


def test_hosted_configuration_deploy_and_poll(clients):
    ac, data, _, account = clients
    app = ac.create_application(Name="shop", Description="d", Tags={"team": "a"})
    assert ac.get_application(ApplicationId=app["Id"])["Name"] == "shop"
    ac.update_application(ApplicationId=app["Id"], Description="new")
    assert ac.list_applications()["Items"][0]["Description"] == "new"
    env = ac.create_environment(ApplicationId=app["Id"], Name="prod")
    assert env["State"] == "READY_FOR_DEPLOYMENT"
    ac.update_environment(ApplicationId=app["Id"], EnvironmentId=env["Id"], Description="p")
    assert [e["Name"] for e in ac.list_environments(ApplicationId=app["Id"])["Items"]] == ["prod"]
    prof = ac.create_configuration_profile(ApplicationId=app["Id"], Name="main", LocationUri="hosted")
    ac.update_configuration_profile(ApplicationId=app["Id"], ConfigurationProfileId=prof["Id"], Description="x")
    assert ac.get_configuration_profile(ApplicationId=app["Id"], ConfigurationProfileId=prof["Id"])["Description"] == "x"
    assert ac.list_configuration_profiles(ApplicationId=app["Id"])["Items"][0]["Type"] == "AWS.Freeform"

    v1 = ac.create_hosted_configuration_version(ApplicationId=app["Id"], ConfigurationProfileId=prof["Id"],
                                                Content=b'{"color":"red"}', ContentType="application/json",
                                                VersionLabel="v1")
    assert v1["VersionNumber"] == 1 and v1["VersionLabel"] == "v1"
    assert code(ac.create_hosted_configuration_version, ApplicationId=app["Id"], ConfigurationProfileId=prof["Id"],
                Content=b"{}", ContentType="application/json", LatestVersionNumber=5) == "ConflictException"
    v2 = ac.create_hosted_configuration_version(ApplicationId=app["Id"], ConfigurationProfileId=prof["Id"],
                                                Content=b'{"color":"blue"}', ContentType="application/json",
                                                LatestVersionNumber=1)
    got = ac.get_hosted_configuration_version(ApplicationId=app["Id"], ConfigurationProfileId=prof["Id"], VersionNumber=1)
    assert got["Content"].read() == b'{"color":"red"}' and got["ContentType"] == "application/json"
    listed = ac.list_hosted_configuration_versions(ApplicationId=app["Id"], ConfigurationProfileId=prof["Id"])["Items"]
    assert [v["VersionNumber"] for v in listed] == [2, 1]

    strategies = {s["Id"] for s in ac.list_deployment_strategies()["Items"]}
    assert "AppConfig.AllAtOnce" in strategies
    strat = ac.create_deployment_strategy(Name="fast", DeploymentDurationInMinutes=0, GrowthFactor=100, ReplicateTo="NONE")
    ac.update_deployment_strategy(DeploymentStrategyId=strat["Id"], FinalBakeTimeInMinutes=1)
    assert ac.get_deployment_strategy(DeploymentStrategyId=strat["Id"])["FinalBakeTimeInMinutes"] == 1

    session = data.start_configuration_session(ApplicationIdentifier="shop", EnvironmentIdentifier="prod",
                                               ConfigurationProfileIdentifier="main")
    assert code(data.get_latest_configuration, ConfigurationToken=session["InitialConfigurationToken"]) == "ResourceNotFoundException"

    dep = ac.start_deployment(ApplicationId=app["Id"], EnvironmentId=env["Id"], DeploymentStrategyId=strat["Id"],
                              ConfigurationProfileId=prof["Id"], ConfigurationVersion="1")
    assert dep["State"] == "COMPLETE" and dep["DeploymentNumber"] == 1
    waiter = ac.get_waiter("deployment_complete")
    waiter.wait(ApplicationId=app["Id"], EnvironmentId=env["Id"], DeploymentNumber=1)
    assert code(ac.stop_deployment, ApplicationId=app["Id"], EnvironmentId=env["Id"], DeploymentNumber=1) == "BadRequestException"

    first = data.get_latest_configuration(ConfigurationToken=session["InitialConfigurationToken"])
    assert first["Configuration"].read() == b'{"color":"red"}' and first["VersionLabel"] == "v1"
    again = data.get_latest_configuration(ConfigurationToken=first["NextPollConfigurationToken"])
    assert again["Configuration"].read() == b"" and again["NextPollIntervalInSeconds"] == 60

    ac.start_deployment(ApplicationId=app["Id"], EnvironmentId=env["Id"], DeploymentStrategyId="AppConfig.AllAtOnce",
                        ConfigurationProfileId=prof["Id"], ConfigurationVersion=str(v2["VersionNumber"]))
    changed = data.get_latest_configuration(ConfigurationToken=again["NextPollConfigurationToken"])
    assert changed["Configuration"].read() == b'{"color":"blue"}'
    assert [d["DeploymentNumber"] for d in ac.list_deployments(ApplicationId=app["Id"], EnvironmentId=env["Id"])["Items"]] == [2, 1]
    assert ac.get_deployment(ApplicationId=app["Id"], EnvironmentId=env["Id"], DeploymentNumber=2)["ConfigurationVersion"] == "2"

    arn = f"arn:aws:appconfig:us-east-1:{account}:application/{app['Id']}"
    ac.tag_resource(ResourceArn=arn, Tags={"env": "p"})
    ac.untag_resource(ResourceArn=arn, TagKeys=["team"])
    assert ac.list_tags_for_resource(ResourceArn=arn)["Tags"] == {"env": "p"}

    ac.delete_hosted_configuration_version(ApplicationId=app["Id"], ConfigurationProfileId=prof["Id"], VersionNumber=1)
    assert code(ac.get_hosted_configuration_version, ApplicationId=app["Id"], ConfigurationProfileId=prof["Id"],
                VersionNumber=1) == "ResourceNotFoundException"
    ac.delete_deployment_strategy(DeploymentStrategyId=strat["Id"])
    ac.delete_configuration_profile(ApplicationId=app["Id"], ConfigurationProfileId=prof["Id"])
    ac.delete_environment(ApplicationId=app["Id"], EnvironmentId=env["Id"])
    ac.delete_application(ApplicationId=app["Id"])
    assert code(ac.get_application, ApplicationId=app["Id"]) == "ResourceNotFoundException"


def test_feature_flags_and_ssm_source(clients):
    ac, data, ssm, _ = clients
    app = ac.create_application(Name="flags")
    env = ac.create_environment(ApplicationId=app["Id"], Name="dev")
    prof = ac.create_configuration_profile(ApplicationId=app["Id"], Name="ff", LocationUri="hosted",
                                           Type="AWS.AppConfig.FeatureFlags")
    doc = {"flags": {"beta": {"name": "beta"}, "dark": {"name": "dark"}},
           "values": {"beta": {"enabled": True}}, "version": "1"}
    assert code(ac.create_hosted_configuration_version, ApplicationId=app["Id"], ConfigurationProfileId=prof["Id"],
                Content=b"not json", ContentType="application/json") == "BadRequestException"
    ac.create_hosted_configuration_version(ApplicationId=app["Id"], ConfigurationProfileId=prof["Id"],
                                           Content=json.dumps(doc).encode(), ContentType="application/json")
    ac.start_deployment(ApplicationId=app["Id"], EnvironmentId=env["Id"], DeploymentStrategyId="AppConfig.AllAtOnce",
                        ConfigurationProfileId=prof["Id"], ConfigurationVersion="1")
    token = data.start_configuration_session(ApplicationIdentifier=app["Id"], EnvironmentIdentifier=env["Id"],
                                             ConfigurationProfileIdentifier=prof["Id"],
                                             RequiredMinimumPollIntervalInSeconds=30)["InitialConfigurationToken"]
    out = data.get_latest_configuration(ConfigurationToken=token)
    assert json.loads(out["Configuration"].read()) == {"beta": {"enabled": True}, "dark": {"enabled": False}}
    assert out["NextPollIntervalInSeconds"] == 30

    ssm.put_parameter(Name="/flags/limit", Value="10", Type="String")
    p = ac.create_configuration_profile(ApplicationId=app["Id"], Name="limit", LocationUri="ssm-parameter:///flags/limit")
    ac.start_deployment(ApplicationId=app["Id"], EnvironmentId=env["Id"], DeploymentStrategyId="AppConfig.AllAtOnce",
                        ConfigurationProfileId=p["Id"], ConfigurationVersion="1")
    token = data.start_configuration_session(ApplicationIdentifier="flags", EnvironmentIdentifier="dev",
                                             ConfigurationProfileIdentifier="limit")["InitialConfigurationToken"]
    assert data.get_latest_configuration(ConfigurationToken=token)["Configuration"].read() == b"10"
    assert code(data.get_latest_configuration, ConfigurationToken="garbage") == "BadRequestException"
