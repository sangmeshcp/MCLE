# verifies(L2): aws/kafka: UpdateStorage, UpdateMonitoring, UpdateSecurity, UpdateConnectivity
# verifies(L2): aws/firehose: StartDeliveryStreamEncryption, StopDeliveryStreamEncryption
# verifies(L2): aws/ses: UpdateConfigurationSetReputationMetricsEnabled
# verifies(L2): aws/autoscaling: DescribeMetricCollectionTypes
import json
import uuid

from test_aws_apigatewayv2 import client, code


def name():
    return f"r-{uuid.uuid4().hex[:8]}"


def test_kafka_updates(mcle):
    msk = client(mcle, "kafka")
    arn = msk.create_cluster(ClusterName=name(), KafkaVersion="3.6.0", NumberOfBrokerNodes=2,
                             BrokerNodeGroupInfo={"InstanceType": "kafka.t3.small", "ClientSubnets": ["a", "b"]})["ClusterArn"]
    version = lambda: msk.describe_cluster(ClusterArn=arn)["ClusterInfo"]["CurrentVersion"]
    msk.update_storage(ClusterArn=arn, CurrentVersion=version(), VolumeSizeGB=200)
    msk.update_monitoring(ClusterArn=arn, CurrentVersion=version(), EnhancedMonitoring="PER_BROKER")
    msk.update_security(ClusterArn=arn, CurrentVersion=version(), ClientAuthentication={"Unauthenticated": {"Enabled": True}})
    msk.update_connectivity(ClusterArn=arn, CurrentVersion=version(), ConnectivityInfo={"PublicAccess": {"Type": "DISABLED"}})
    info = msk.describe_cluster(ClusterArn=arn)["ClusterInfo"]
    assert info["EnhancedMonitoring"] == "PER_BROKER"
    assert info["BrokerNodeGroupInfo"]["StorageInfo"]["EbsStorageInfo"]["VolumeSize"] == 200
    assert code(lambda: msk.update_security(ClusterArn=arn, CurrentVersion=version(), ClientAuthentication={"Sasl": {"Iam": {"Enabled": True}}})) == "BadRequestException"
    assert code(lambda: msk.update_storage(ClusterArn=arn, CurrentVersion="old", VolumeSizeGB=1)) == "BadRequestException"
    msk.delete_cluster(ClusterArn=arn)


def test_firehose_encryption(mcle):
    s3, fh = client(mcle, "s3"), client(mcle, "firehose")
    bucket, stream = name(), name()
    s3.create_bucket(Bucket=bucket)
    fh.create_delivery_stream(DeliveryStreamName=stream, ExtendedS3DestinationConfiguration={
        "BucketARN": f"arn:aws:s3:::{bucket}", "RoleARN": "arn:aws:iam::000000000000:role/f"})
    status = lambda: fh.describe_delivery_stream(DeliveryStreamName=stream)["DeliveryStreamDescription"]["DeliveryStreamEncryptionConfiguration"]
    fh.start_delivery_stream_encryption(DeliveryStreamName=stream)
    assert status() == {"Status": "ENABLED", "KeyType": "AWS_OWNED_CMK"}
    assert code(lambda: fh.start_delivery_stream_encryption(DeliveryStreamName=stream, DeliveryStreamEncryptionConfigurationInput={"KeyType": "CUSTOMER_MANAGED_CMK"})) == "InvalidArgumentException"
    fh.stop_delivery_stream_encryption(DeliveryStreamName=stream)
    assert status() == {"Status": "DISABLED"}
    fh.delete_delivery_stream(DeliveryStreamName=stream)


def test_ses_reputation_and_metric_types(mcle):
    ses, n = client(mcle, "ses"), name()
    ses.create_configuration_set(ConfigurationSet={"Name": n})
    reputation = lambda: ses.describe_configuration_set(ConfigurationSetName=n, ConfigurationSetAttributeNames=["reputationOptions"])["ReputationOptions"]["ReputationMetricsEnabled"]
    ses.update_configuration_set_reputation_metrics_enabled(ConfigurationSetName=n, Enabled=True)
    assert reputation() is True
    ses.update_configuration_set_reputation_metrics_enabled(ConfigurationSetName=n, Enabled=False)
    assert reputation() is False
    ses.delete_configuration_set(ConfigurationSetName=n)

    metrics = client(mcle, "autoscaling").describe_metric_collection_types()
    assert {"Metric": "GroupInServiceInstances"} in metrics["Metrics"]
    assert metrics["Granularities"] == [{"Granularity": "1Minute"}]


# verifies(L2): aws/appconfig: GetConfiguration
def test_appconfig_get_configuration(mcle):
    ac = client(mcle, "appconfig")
    app = ac.create_application(Name=name())["Id"]
    env = ac.create_environment(ApplicationId=app, Name="e")["Id"]
    profile = ac.create_configuration_profile(ApplicationId=app, Name="p", LocationUri="hosted")["Id"]
    ac.create_hosted_configuration_version(ApplicationId=app, ConfigurationProfileId=profile, Content=b'{"a":1}', ContentType="application/json")
    strategy = ac.create_deployment_strategy(Name=name(), DeploymentDurationInMinutes=0, GrowthFactor=100, ReplicateTo="NONE")["Id"]
    at = dict(Application=app, Environment="e", Configuration="p", ClientId="c")
    assert code(lambda: ac.get_configuration(**at)) == "ResourceNotFoundException"
    ac.start_deployment(ApplicationId=app, EnvironmentId=env, ConfigurationProfileId=profile, ConfigurationVersion="1", DeploymentStrategyId=strategy)
    got = ac.get_configuration(**at)
    assert json.loads(got["Content"].read()) == {"a": 1} and got["ConfigurationVersion"] == "1"
    assert ac.get_configuration(**at, ClientConfigurationVersion="1")["Content"].read() == b""
