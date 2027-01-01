# verifies(L2): aws/cloudtrail: CreateTrail, GetTrail, UpdateTrail, DeleteTrail, DescribeTrails, ListTrails
# verifies(L2): aws/cloudtrail: GetTrailStatus, StartLogging, StopLogging, PutEventSelectors, GetEventSelectors
# verifies(L2): aws/cloudtrail: PutInsightSelectors, GetInsightSelectors, AddTags, RemoveTags, ListTags
# verifies(L2): aws/cloudtrail: CreateEventDataStore, GetEventDataStore, UpdateEventDataStore, ListEventDataStores
# verifies(L2): aws/cloudtrail: DeleteEventDataStore, RestoreEventDataStore
# verifies(L2): aws/cloudtrail: StartEventDataStoreIngestion, StopEventDataStoreIngestion
import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError


def client(sandbox, name, region="us-east-1"):
    url, sb = sandbox
    return boto3.client(name, endpoint_url=url, region_name=region, aws_access_key_id=sb["access_key"],
                        aws_secret_access_key="x", config=Config(retries={"max_attempts": 1}))


def error_of(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_trails(sandbox):
    s3, ct, sns = client(sandbox, "s3"), client(sandbox, "cloudtrail"), client(sandbox, "sns")
    west = client(sandbox, "cloudtrail", "us-west-2")
    s3.create_bucket(Bucket="audit-logs")
    assert error_of(ct.create_trail, Name="main", S3BucketName="no-such-bucket") == "S3BucketDoesNotExistException"
    assert error_of(ct.create_trail, Name="a..b", S3BucketName="audit-logs") == "InvalidTrailNameException"
    assert error_of(ct.create_trail, Name="main", S3BucketName="audit-logs", IsMultiRegionTrail=True,
                    IncludeGlobalServiceEvents=False) == "InvalidParameterCombinationException"
    assert error_of(ct.create_trail, Name="main", S3BucketName="audit-logs",
                    SnsTopicName="absent") == "InsufficientSnsTopicPolicyException"
    assert error_of(ct.create_trail, Name="main", S3BucketName="audit-logs",
                    KmsKeyId="alias/absent") == "KmsKeyNotFoundException"
    sns.create_topic(Name="trail-events")
    made = ct.create_trail(Name="main", S3BucketName="audit-logs", S3KeyPrefix="p", SnsTopicName="trail-events",
                           IsMultiRegionTrail=True, TagsList=[{"Key": "env", "Value": "test"}])
    arn = made["TrailARN"]
    assert arn == "arn:aws:cloudtrail:us-east-1:000000000000:trail/main"
    assert made["SnsTopicARN"].endswith(":trail-events")
    assert error_of(ct.create_trail, Name="main", S3BucketName="audit-logs") == "TrailAlreadyExistsException"

    status = ct.get_trail_status(Name="main")
    assert status["IsLogging"] is False and "LatestDeliveryTime" not in status
    ct.start_logging(Name=arn)
    assert ct.get_trail_status(Name="main")["IsLogging"] is True
    assert error_of(west.stop_logging, Name=arn) == "InvalidHomeRegionException"
    ct.stop_logging(Name="main")
    status = ct.get_trail_status(Name=arn)
    assert status["IsLogging"] is False and status["StopLoggingTime"] >= status["StartLoggingTime"]

    assert west.get_trail(Name=arn)["Trail"]["HomeRegion"] == "us-east-1"
    assert [t["Name"] for t in west.describe_trails()["trailList"]] == ["main"]
    assert west.describe_trails(includeShadowTrails=False)["trailList"] == []
    assert west.list_trails()["Trails"][0]["TrailARN"] == arn
    updated = ct.update_trail(Name="main", EnableLogFileValidation=True, S3KeyPrefix="", SnsTopicName="")
    assert updated["LogFileValidationEnabled"] is True
    trail = ct.get_trail(Name="main")["Trail"]
    assert "S3KeyPrefix" not in trail and "SnsTopicName" not in trail

    default = ct.get_event_selectors(TrailName="main")["EventSelectors"]
    assert default == [{"ReadWriteType": "All", "IncludeManagementEvents": True, "DataResources": [],
                        "ExcludeManagementEventSources": []}]
    ct.put_event_selectors(TrailName="main", EventSelectors=[
        {"ReadWriteType": "WriteOnly", "DataResources": [{"Type": "AWS::S3::Object", "Values": ["arn:aws:s3"]}]}])
    assert ct.get_trail(Name="main")["Trail"]["HasCustomEventSelectors"] is True
    ct.put_event_selectors(TrailName="main", AdvancedEventSelectors=[
        {"FieldSelectors": [{"Field": "eventCategory", "Equals": ["Management"]}]}])
    got = ct.get_event_selectors(TrailName="main")
    assert "EventSelectors" not in got and got["AdvancedEventSelectors"][0]["FieldSelectors"]
    assert error_of(ct.put_event_selectors, TrailName="main", AdvancedEventSelectors=[
        {"FieldSelectors": [{"Field": "eventName", "Equals": ["PutObject"]}]}]) == "InvalidEventSelectorsException"

    assert error_of(ct.get_insight_selectors, TrailName="main") == "InsightNotEnabledException"
    ct.put_insight_selectors(TrailName="main", InsightSelectors=[{"InsightType": "ApiCallRateInsight"}])
    assert ct.get_insight_selectors(TrailName="main")["InsightSelectors"] == [{"InsightType": "ApiCallRateInsight"}]

    ct.add_tags(ResourceId=arn, TagsList=[{"Key": "team", "Value": "sec"}])
    ct.remove_tags(ResourceId=arn, TagsList=[{"Key": "env"}])
    assert ct.list_tags(ResourceIdList=[arn])["ResourceTagList"][0]["TagsList"] == [{"Key": "team", "Value": "sec"}]
    assert error_of(ct.add_tags, ResourceId=arn + "x", TagsList=[]) == "ResourceNotFoundException"

    with pytest.raises(ClientError) as e:
        ct.lookup_events()
    assert e.value.response["ResponseMetadata"]["HTTPStatusCode"] == 501
    ct.delete_trail(Name="main")
    assert error_of(ct.get_trail, Name="main") == "TrailNotFoundException"


def test_event_data_stores(sandbox):
    ct = client(sandbox, "cloudtrail")
    made = ct.create_event_data_store(Name="events", TagsList=[{"Key": "k", "Value": "v"}])
    arn = made["EventDataStoreArn"]
    assert made["Status"] == "ENABLED" and made["RetentionPeriod"] == 366
    assert error_of(ct.create_event_data_store, Name="events") == "EventDataStoreAlreadyExistsException"
    assert ct.get_event_data_store(EventDataStore=arn.rsplit("/", 1)[1])["Name"] == "events"
    ct.stop_event_data_store_ingestion(EventDataStore=arn)
    assert ct.get_event_data_store(EventDataStore=arn)["Status"] == "STOPPED_INGESTION"
    ct.start_event_data_store_ingestion(EventDataStore=arn)
    assert error_of(ct.start_event_data_store_ingestion, EventDataStore=arn) == "InvalidEventDataStoreStatusException"
    assert error_of(ct.delete_event_data_store, EventDataStore=arn) == "EventDataStoreTerminationProtectedException"
    assert ct.update_event_data_store(EventDataStore=arn, TerminationProtectionEnabled=False,
                                      RetentionPeriod=30)["RetentionPeriod"] == 30
    assert ct.list_tags(ResourceIdList=[arn])["ResourceTagList"][0]["TagsList"] == [{"Key": "k", "Value": "v"}]
    ct.delete_event_data_store(EventDataStore=arn)
    assert ct.get_event_data_store(EventDataStore=arn)["Status"] == "PENDING_DELETION"
    assert error_of(ct.update_event_data_store, EventDataStore=arn, Name="x2x") == "InactiveEventDataStoreException"
    assert ct.restore_event_data_store(EventDataStore=arn)["Status"] == "ENABLED"
    assert [s["Name"] for s in ct.list_event_data_stores()["EventDataStores"]] == ["events"]
