# verifies(L2): aws/apprunner: CreateService, DescribeService, UpdateService, PauseService, ResumeService, DeleteService, StartDeployment, ListServices, ListOperations
# verifies(L2): aws/apprunner: CreateConnection, ListConnections, DeleteConnection, CreateVpcConnector, DescribeVpcConnector, ListVpcConnectors, DeleteVpcConnector
# verifies(L2): aws/apprunner: CreateAutoScalingConfiguration, DescribeAutoScalingConfiguration, DeleteAutoScalingConfiguration, ListAutoScalingConfigurations
# verifies(L2): aws/apprunner: UpdateDefaultAutoScalingConfiguration, ListServicesForAutoScalingConfiguration, TagResource, UntagResource, ListTagsForResource
"""AWS App Runner with boto3."""

from aws_catalogue import client, code, denied, enforce
from conftest import start

IMAGE = {"ImageRepository": {"ImageIdentifier": "public.ecr.aws/aws-containers/hello-app-runner:latest",
                             "ImageRepositoryType": "ECR_PUBLIC"}}


def status(a, arn):
    return a.describe_service(ServiceArn=arn)["Service"]["Status"]


def test_service_lifecycle(mcle):
    a = client(mcle, "apprunner")
    made = a.create_service(ServiceName="web-app", SourceConfiguration=IMAGE, Tags=[{"Key": "a", "Value": "1"}])
    arn = made["Service"]["ServiceArn"]
    assert made["Service"]["Status"] == "OPERATION_IN_PROGRESS"
    assert code(a.pause_service, ServiceArn=arn) == "InvalidStateException"
    assert status(a, arn) == "RUNNING"
    assert code(a.create_service, ServiceName="web-app", SourceConfiguration=IMAGE) == "InvalidRequestException"
    assert code(a.resume_service, ServiceArn=arn) == "InvalidStateException"
    assert a.pause_service(ServiceArn=arn)["Service"]["Status"] == "OPERATION_IN_PROGRESS"
    assert status(a, arn) == "PAUSED"
    a.resume_service(ServiceArn=arn)
    assert status(a, arn) == "RUNNING"
    a.update_service(ServiceArn=arn, InstanceConfiguration={"Memory": "4096"})
    assert a.describe_service(ServiceArn=arn)["Service"]["InstanceConfiguration"] == {"Cpu": "1024", "Memory": "4096"}
    a.start_deployment(ServiceArn=arn)
    assert status(a, arn) == "RUNNING"
    ops = a.list_operations(ServiceArn=arn)["OperationSummaryList"]
    assert [o["Type"] for o in ops] == ["START_DEPLOYMENT", "UPDATE_SERVICE", "RESUME_SERVICE",
                                        "PAUSE_SERVICE", "CREATE_SERVICE"]
    assert {o["Status"] for o in ops} == {"SUCCEEDED"}
    assert arn in [s["ServiceArn"] for s in a.list_services()["ServiceSummaryList"]]
    a.delete_service(ServiceArn=arn)
    assert status(a, arn) == "DELETED"
    assert arn not in [s["ServiceArn"] for s in a.list_services()["ServiceSummaryList"]]
    assert code(a.describe_service, ServiceArn=arn + "x") == "ResourceNotFoundException"
    assert code(a.create_service, ServiceName="private", SourceConfiguration={"ImageRepository": {
        "ImageIdentifier": "000000000000.dkr.ecr.us-east-1.amazonaws.com/x:1",
        "ImageRepositoryType": "ECR"}}) == "InvalidRequestException"


def test_connections_scaling_connectors_and_tags(mcle):
    a = client(mcle, "apprunner", region="us-west-2")
    connection = a.create_connection(ConnectionName="github", ProviderType="GITHUB")["Connection"]
    assert connection["Status"] == "PENDING_HANDSHAKE"
    [listed] = a.list_connections(ConnectionName="github")["ConnectionSummaryList"]
    assert listed["Status"] == "AVAILABLE"

    first = a.create_auto_scaling_configuration(AutoScalingConfigurationName="burst", MaxSize=5)[
        "AutoScalingConfiguration"]["AutoScalingConfigurationArn"]
    second = a.create_auto_scaling_configuration(AutoScalingConfigurationName="burst", MinSize=2)[
        "AutoScalingConfiguration"]
    assert second["AutoScalingConfigurationRevision"] == 2 and second["Latest"]
    scaling = second["AutoScalingConfigurationArn"]
    assert not a.describe_auto_scaling_configuration(AutoScalingConfigurationArn=first)[
        "AutoScalingConfiguration"]["Latest"]
    names = [c["AutoScalingConfigurationName"]
             for c in a.list_auto_scaling_configurations()["AutoScalingConfigurationSummaryList"]]
    assert sorted(names) == ["DefaultConfiguration", "burst"]

    connector = a.create_vpc_connector(VpcConnectorName="private", Subnets=["subnet-1"])["VpcConnector"]
    cid = connector["VpcConnectorArn"]
    assert a.describe_vpc_connector(VpcConnectorArn=cid)["VpcConnector"]["Status"] == "ACTIVE"
    assert a.list_vpc_connectors()["VpcConnectors"]

    service = a.create_service(
        ServiceName="from-code", AutoScalingConfigurationArn=scaling,
        SourceConfiguration={"AuthenticationConfiguration": {"ConnectionArn": connection["ConnectionArn"]},
                             "CodeRepository": {"RepositoryUrl": "https://github.com/example/app",
                                                "SourceCodeVersion": {"Type": "BRANCH", "Value": "main"}}},
        NetworkConfiguration={"EgressConfiguration": {"EgressType": "VPC", "VpcConnectorArn": cid}},
    )["Service"]["ServiceArn"]
    assert a.list_services_for_auto_scaling_configuration(AutoScalingConfigurationArn=scaling)[
        "ServiceArnList"] == [service]
    for call, kwargs in [(a.delete_connection, {"ConnectionArn": connection["ConnectionArn"]}),
                         (a.delete_vpc_connector, {"VpcConnectorArn": cid}),
                         (a.delete_auto_scaling_configuration, {"AutoScalingConfigurationArn": scaling})]:
        assert code(call, **kwargs) == "InvalidRequestException"

    a.tag_resource(ResourceArn=service, Tags=[{"Key": "k", "Value": "v"}, {"Key": "x", "Value": "y"}])
    a.untag_resource(ResourceArn=service, TagKeys=["x"])
    assert a.list_tags_for_resource(ResourceArn=service)["Tags"] == [{"Key": "k", "Value": "v"}]

    a.describe_service(ServiceArn=service)
    a.delete_service(ServiceArn=service)
    a.describe_service(ServiceArn=service)
    a.update_default_auto_scaling_configuration(AutoScalingConfigurationArn=scaling)
    assert a.describe_auto_scaling_configuration(AutoScalingConfigurationArn=scaling)[
        "AutoScalingConfiguration"]["IsDefault"]
    gone = a.delete_auto_scaling_configuration(AutoScalingConfigurationArn=first)["AutoScalingConfiguration"]
    assert gone["Status"] == "inactive"
    a.delete_connection(ConnectionArn=connection["ConnectionArn"])
    assert a.delete_vpc_connector(VpcConnectorArn=cid)["VpcConnector"]["Status"] == "INACTIVE"


def test_apprunner_permissions_under_enforce():
    for url in start():
        role = "arn:aws:iam::000000000000:role/runner"
        [a] = enforce(url, ["apprunner"],
                      {"Effect": "Allow", "Action": "apprunner:*",
                       "Resource": "arn:aws:apprunner:us-east-1:000000000000:service/team-*"})
        arn = a.create_service(ServiceName="team-web", SourceConfiguration=IMAGE)["Service"]["ServiceArn"]
        a.describe_service(ServiceArn=arn)
        denied(a.create_service, ServiceName="other", SourceConfiguration=IMAGE)
        denied(a.create_service, ServiceName="team-role", SourceConfiguration=IMAGE,
               InstanceConfiguration={"InstanceRoleArn": role})
        denied(a.create_connection, ConnectionName="team-c", ProviderType="GITHUB")
