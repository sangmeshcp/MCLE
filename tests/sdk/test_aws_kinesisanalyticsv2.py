# verifies(L2): aws/kinesisanalyticsv2: CreateApplication, DescribeApplication, ListApplications, UpdateApplication, DeleteApplication, StartApplication, StopApplication
# verifies(L2): aws/kinesisanalyticsv2: AddApplicationInput, AddApplicationOutput, DeleteApplicationOutput, AddApplicationReferenceDataSource, DeleteApplicationReferenceDataSource
# verifies(L2): aws/kinesisanalyticsv2: AddApplicationInputProcessingConfiguration, DeleteApplicationInputProcessingConfiguration
# verifies(L2): aws/kinesisanalyticsv2: AddApplicationCloudWatchLoggingOption, DeleteApplicationCloudWatchLoggingOption, AddApplicationVpcConfiguration, DeleteApplicationVpcConfiguration
# verifies(L2): aws/kinesisanalyticsv2: DescribeApplicationSnapshot, ListApplicationSnapshots, DeleteApplicationSnapshot, ListApplicationVersions, DescribeApplicationVersion
# verifies(L2): aws/kinesisanalyticsv2: ListApplicationOperations, DescribeApplicationOperation, UpdateApplicationMaintenanceConfiguration, TagResource, UntagResource, ListTagsForResource
# verifies(L1): aws/kinesisanalyticsv2: CreateApplicationSnapshot, RollbackApplication
"""Managed Service for Apache Flink: records, and running over the stand-in container CLI. No real
Flink image runs."""
import pytest
from botocore.exceptions import ClientError

from compute_fake import emulator, linux, until
from test_aws_iam_resources import client

ROLE = "arn:aws:iam::000000000000:role/flink"


def code(error):
    return error.value.response["Error"]["Code"]


def configuration(**more):
    return {"ApplicationCodeConfiguration": {"CodeContentType": "ZIPFILE", "CodeContent": {
        "S3ContentLocation": {"BucketARN": "arn:aws:s3:::flink-code", "FileKey": "app.jar"}}},
        "EnvironmentProperties": {"PropertyGroups": [
            {"PropertyGroupId": "g", "PropertyMap": {"k": "v"}}]}, **more}


def setup(url):
    s3 = client(url, "s3")
    if not any(b["Name"] == "flink-code" for b in s3.list_buckets()["Buckets"]):
        s3.create_bucket(Bucket="flink-code")
    s3.put_object(Bucket="flink-code", Key="app.jar", Body=b"PK\x03\x04jar")
    return client(url, "kinesisanalyticsv2")


def status(k, name="a"):
    return k.describe_application(ApplicationName=name)["ApplicationDetail"]["ApplicationStatus"]


def test_records(mcle):
    k = setup(mcle)
    made = k.create_application(ApplicationName="a", RuntimeEnvironment="FLINK-1_20",
                                ServiceExecutionRole=ROLE, Tags=[{"Key": "t", "Value": "1"}],
                                ApplicationConfiguration=configuration())["ApplicationDetail"]
    flink = made["ApplicationConfigurationDescription"]["FlinkApplicationConfigurationDescription"]
    assert flink["ParallelismConfigurationDescription"]["CurrentParallelism"] == 1
    assert made["ApplicationVersionId"] == 1
    with pytest.raises(ClientError) as e:
        k.create_application(ApplicationName="a", RuntimeEnvironment="FLINK-1_20",
                             ServiceExecutionRole=ROLE)
    assert code(e) == "ResourceInUseException"
    with pytest.raises(ClientError) as e:
        k.start_application(ApplicationName="a")
    assert code(e) == "InvalidRequestException"
    updated = k.update_application(ApplicationName="a", CurrentApplicationVersionId=1,
                                   ApplicationConfigurationUpdate={"FlinkApplicationConfigurationUpdate": {
                                       "ParallelismConfigurationUpdate": {
                                           "ConfigurationTypeUpdate": "CUSTOM", "ParallelismUpdate": 3}}})
    detail = updated["ApplicationDetail"]
    assert detail["ApplicationVersionId"] == 2
    assert updated["OperationId"]
    with pytest.raises(ClientError) as e:
        k.update_application(ApplicationName="a", CurrentApplicationVersionId=1)
    assert code(e) == "ConcurrentModificationException"
    first = k.describe_application_version(ApplicationName="a", ApplicationVersionId=1)
    assert first["ApplicationVersionDetail"]["ApplicationVersionId"] == 1
    assert [v["ApplicationVersionId"] for v in
            k.list_application_versions(ApplicationName="a")["ApplicationVersionSummaries"]] == [2, 1]
    operations = k.list_application_operations(ApplicationName="a")["ApplicationOperationInfoList"]
    found = k.describe_application_operation(ApplicationName="a",
                                             OperationId=operations[0]["OperationId"])
    assert found["ApplicationOperationInfoDetails"]["Operation"] == "UpdateApplication"

    added = k.add_application_cloud_watch_logging_option(
        ApplicationName="a", CurrentApplicationVersionId=2, CloudWatchLoggingOption={
            "LogStreamARN": "arn:aws:logs:us-east-1:000000000000:log-group:g:log-stream:s"})
    k.delete_application_cloud_watch_logging_option(
        ApplicationName="a", CurrentApplicationVersionId=3, CloudWatchLoggingOptionId=added[
            "CloudWatchLoggingOptionDescriptions"][0]["CloudWatchLoggingOptionId"])
    vpc = k.add_application_vpc_configuration(
        ApplicationName="a", CurrentApplicationVersionId=4,
        VpcConfiguration={"SubnetIds": ["subnet-1"], "SecurityGroupIds": ["sg-1"]})
    k.delete_application_vpc_configuration(
        ApplicationName="a", CurrentApplicationVersionId=5,
        VpcConfigurationId=vpc["VpcConfigurationDescription"]["VpcConfigurationId"])
    window = k.update_application_maintenance_configuration(
        ApplicationName="a", ApplicationMaintenanceConfigurationUpdate={
            "ApplicationMaintenanceWindowStartTimeUpdate": "22:00"})
    assert window["ApplicationMaintenanceConfigurationDescription"][
        "ApplicationMaintenanceWindowEndTime"] == "06:00"

    arn = made["ApplicationARN"]
    k.tag_resource(ResourceARN=arn, Tags=[{"Key": "u", "Value": "2"}])
    k.untag_resource(ResourceARN=arn, TagKeys=["t"])
    assert k.list_tags_for_resource(ResourceARN=arn)["Tags"] == [{"Key": "u", "Value": "2"}]
    assert [a["ApplicationName"] for a in k.list_applications()["ApplicationSummaries"]] == ["a"]
    k.delete_application(ApplicationName="a", CreateTimestamp=made["CreateTimestamp"])
    with pytest.raises(ClientError) as e:
        k.describe_application(ApplicationName="a")
    assert code(e) == "ResourceNotFoundException"


def test_sql_records(mcle):
    k = setup(mcle)
    k.create_application(ApplicationName="s", RuntimeEnvironment="SQL-1_0",
                         ServiceExecutionRole=ROLE)
    schema = {"RecordFormat": {"RecordFormatType": "JSON"},
              "RecordColumns": [{"Name": "c", "SqlType": "INT"}]}
    stream = {"ResourceARN": "arn:aws:kinesis:us-east-1:000000000000:stream/s"}
    added = k.add_application_input(ApplicationName="s", CurrentApplicationVersionId=1, Input={
        "NamePrefix": "in", "KinesisStreamsInput": stream, "InputSchema": schema})
    input_id = added["InputDescriptions"][0]["InputId"]
    processed = k.add_application_input_processing_configuration(
        ApplicationName="s", CurrentApplicationVersionId=2, InputId=input_id,
        InputProcessingConfiguration={"InputLambdaProcessor": {
            "ResourceARN": "arn:aws:lambda:us-east-1:000000000000:function:f"}})
    assert processed["InputProcessingConfigurationDescription"]
    k.delete_application_input_processing_configuration(
        ApplicationName="s", CurrentApplicationVersionId=3, InputId=input_id)
    out = k.add_application_output(ApplicationName="s", CurrentApplicationVersionId=4, Output={
        "Name": "out", "KinesisStreamsOutput": stream,
        "DestinationSchema": {"RecordFormatType": "JSON"}})
    k.delete_application_output(ApplicationName="s", CurrentApplicationVersionId=5,
                                OutputId=out["OutputDescriptions"][0]["OutputId"])
    ref = k.add_application_reference_data_source(
        ApplicationName="s", CurrentApplicationVersionId=6, ReferenceDataSource={
            "TableName": "t", "ReferenceSchema": schema, "S3ReferenceDataSource": {
                "BucketARN": "arn:aws:s3:::flink-code", "FileKey": "app.jar"}})
    k.delete_application_reference_data_source(
        ApplicationName="s", CurrentApplicationVersionId=7,
        ReferenceId=ref["ReferenceDataSourceDescriptions"][0]["ReferenceId"])


@linux
def test_run_snapshot_rollback_stop(tmp_path):
    for engine in emulator(tmp_path, {}):
        k = setup(engine.url)
        k.create_application(
            ApplicationName="a", RuntimeEnvironment="FLINK-1_20", ServiceExecutionRole=ROLE,
            ApplicationConfiguration=configuration(
                ApplicationSnapshotConfiguration={"SnapshotsEnabled": True}))
        assert k.start_application(ApplicationName="a")["OperationId"]
        until(lambda: status(k) == "RUNNING", "the application")
        runs = until(lambda: engine.commands("run ")[1:] and engine.commands("run "), "two containers")
        assert "flink:1.20-java17 standalone-job -Dparallelism.default=1" in runs[0]
        assert "flink:1.20-java17 taskmanager" in runs[1]
        assert "/opt/flink/usrlib" in runs[0] and "/etc/flink" in runs[0]
        assert "AWS_SECRET_ACCESS_KEY=" not in " ".join(runs)
        with pytest.raises(ClientError) as e:
            k.start_application(ApplicationName="a")
        assert code(e) == "ResourceInUseException"

        k.create_application_snapshot(ApplicationName="a", SnapshotName="s1")
        made = k.describe_application_snapshot(ApplicationName="a", SnapshotName="s1")["SnapshotDetails"]
        assert made["SnapshotStatus"] == "READY"
        assert len(k.list_application_snapshots(ApplicationName="a")["SnapshotSummaries"]) == 1
        k.delete_application_snapshot(ApplicationName="a", SnapshotName="s1",
                                      SnapshotCreationTimestamp=made["SnapshotCreationTimestamp"])

        k.update_application(ApplicationName="a", CurrentApplicationVersionId=1,
                             ApplicationConfigurationUpdate={"EnvironmentPropertyUpdates": {
                                 "PropertyGroups": []}})
        until(lambda: len(engine.commands("run ")) == 4, "new containers")
        until(lambda: status(k) == "RUNNING", "the application")
        back = k.rollback_application(ApplicationName="a", CurrentApplicationVersionId=2)
        assert back["ApplicationDetail"]["ApplicationVersionRolledBackFrom"] == 2
        until(lambda: len(engine.commands("run ")) == 6, "new containers")
        until(lambda: status(k) == "RUNNING", "the application")
        k.stop_application(ApplicationName="a")
        assert status(k) == "READY"
        until(lambda: sum(len(r) for r in engine.removed()) >= 6, "the containers to go")
