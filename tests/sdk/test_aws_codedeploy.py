# verifies(L2): aws/codedeploy: CreateApplication, GetApplication, BatchGetApplications, ListApplications, UpdateApplication, DeleteApplication
# verifies(L2): aws/codedeploy: CreateDeploymentGroup, GetDeploymentGroup, ListDeploymentGroups, UpdateDeploymentGroup, DeleteDeploymentGroup
# verifies(L2): aws/codedeploy: CreateDeploymentConfig, GetDeploymentConfig, ListDeploymentConfigs, DeleteDeploymentConfig
# verifies(L2): aws/codedeploy: TagResource, UntagResource, ListTagsForResource, ListDeployments
# verifies(L1): aws/codedeploy: CreateDeployment
import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

ROLE = "arn:aws:iam::000000000000:role/deploy"


def client(sandbox):
    url, sb = sandbox
    return boto3.client("codedeploy", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x",
                        config=Config(retries={"max_attempts": 1}))


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_applications_groups_and_configurations(sandbox):
    cd = client(sandbox)
    cd.create_application(applicationName="app", tags=[{"Key": "a", "Value": "1"}])
    assert code(cd.create_application, applicationName="app") == "ApplicationAlreadyExistsException"
    assert cd.get_application(applicationName="app")["application"]["computePlatform"] == "Server"
    cd.create_deployment_config(deploymentConfigName="most",
                                minimumHealthyHosts={"type": "FLEET_PERCENT", "value": 75})
    assert cd.get_deployment_config(deploymentConfigName="most")[
        "deploymentConfigInfo"]["minimumHealthyHosts"]["value"] == 75
    assert "CodeDeployDefault.AllAtOnce" in cd.list_deployment_configs()["deploymentConfigsList"]
    cd.create_deployment_group(applicationName="app", deploymentGroupName="g", serviceRoleArn=ROLE,
                               deploymentConfigName="most", autoScalingGroups=["asg"])
    group = cd.get_deployment_group(applicationName="app", deploymentGroupName="g")["deploymentGroupInfo"]
    assert group["autoScalingGroups"] == [{"name": "asg"}] and group["outdatedInstancesStrategy"] == "UPDATE"
    assert code(cd.delete_deployment_config, deploymentConfigName="most") == "DeploymentConfigInUseException"
    assert code(cd.create_deployment_group, applicationName="app", deploymentGroupName="h",
                serviceRoleArn=ROLE, deploymentConfigName="CodeDeployDefault.LambdaAllAtOnce") \
        == "InvalidDeploymentConfigNameException"
    cd.update_deployment_group(applicationName="app", currentDeploymentGroupName="g",
                               newDeploymentGroupName="g2",
                               deploymentConfigName="CodeDeployDefault.HalfAtATime")
    cd.update_application(applicationName="app", newApplicationName="app2")
    assert cd.list_applications()["applications"] == ["app2"]
    assert cd.list_deployment_groups(applicationName="app2")["deploymentGroups"] == ["g2"]
    assert len(cd.batch_get_applications(applicationNames=["app2"])["applicationsInfo"]) == 1
    arn = "arn:aws:codedeploy:us-east-1:000000000000:application:app2"
    cd.tag_resource(ResourceArn=arn, Tags=[{"Key": "b", "Value": "2"}])
    cd.untag_resource(ResourceArn=arn, TagKeys=["a"])
    assert cd.list_tags_for_resource(ResourceArn=arn)["Tags"] == [{"Key": "b", "Value": "2"}]
    cd.delete_deployment_config(deploymentConfigName="most")

    assert cd.list_deployments()["deployments"] == []
    with pytest.raises(ClientError) as e:
        cd.create_deployment(applicationName="app2", deploymentGroupName="g2")
    assert "does not run deployments" in e.value.response["Error"]["Message"]
    cd.delete_deployment_group(applicationName="app2", deploymentGroupName="g2")
    cd.delete_application(applicationName="app2")
    assert code(cd.get_application, applicationName="app2") == "ApplicationDoesNotExistException"
