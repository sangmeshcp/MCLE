# verifies(L2): aws/config: PutConfigurationRecorder, DescribeConfigurationRecorders, DescribeConfigurationRecorderStatus
# verifies(L2): aws/config: StartConfigurationRecorder, StopConfigurationRecorder, DeleteConfigurationRecorder
# verifies(L2): aws/config: PutDeliveryChannel, DescribeDeliveryChannels, DeleteDeliveryChannel
# verifies(L2): aws/config: PutRetentionConfiguration, DescribeRetentionConfigurations, DeleteRetentionConfiguration
# verifies(L2): aws/config: PutConfigRule, DescribeConfigRules, DeleteConfigRule, StartConfigRulesEvaluation
# verifies(L2): aws/config: PutEvaluations, DescribeComplianceByConfigRule, GetComplianceDetailsByConfigRule
# verifies(L2): aws/config: PutConfigurationAggregator, DescribeConfigurationAggregators, DeleteConfigurationAggregator
# verifies(L2): aws/config: PutAggregationAuthorization, DescribeAggregationAuthorizations, DeleteAggregationAuthorization
# verifies(L2): aws/config: PutResourceConfig, DeleteResourceConfig, GetResourceConfigHistory, ListDiscoveredResources
# verifies(L2): aws/config: BatchGetResourceConfig, TagResource, UntagResource, ListTagsForResource
import io
import json
import time
import urllib.request
import zipfile

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

ROLE = "arn:aws:iam::000000000000:role/config"


def client(sandbox, name):
    url, sb = sandbox
    return boto3.client(name, endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"],
                        aws_secret_access_key="x", config=Config(retries={"max_attempts": 1}))


def error_of(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def recording(sandbox):
    s3, cfg = client(sandbox, "s3"), client(sandbox, "config")
    s3.create_bucket(Bucket="config-delivery")
    cfg.put_configuration_recorder(ConfigurationRecorder={"name": "default", "roleARN": ROLE})
    cfg.put_delivery_channel(DeliveryChannel={"name": "default", "s3BucketName": "config-delivery"})
    cfg.start_configuration_recorder(ConfigurationRecorderName="default")
    return cfg


def test_recorder_and_channel(sandbox):
    cfg = client(sandbox, "config")
    assert error_of(cfg.put_delivery_channel,
                    DeliveryChannel={"s3BucketName": "x-bucket"}) == "NoAvailableConfigurationRecorderException"
    cfg.put_configuration_recorder(ConfigurationRecorder={"roleARN": ROLE})
    assert error_of(cfg.put_configuration_recorder, ConfigurationRecorder={
        "name": "other", "roleARN": ROLE}) == "MaxNumberOfConfigurationRecordersExceededException"
    assert error_of(cfg.put_configuration_recorder, ConfigurationRecorder={
        "roleARN": ROLE, "recordingGroup": {"allSupported": False}}) == "InvalidRecordingGroupException"
    assert error_of(cfg.start_configuration_recorder,
                    ConfigurationRecorderName="default") == "NoAvailableDeliveryChannelException"
    assert error_of(cfg.put_delivery_channel,
                    DeliveryChannel={"s3BucketName": "absent-bucket"}) == "NoSuchBucketException"
    client(sandbox, "s3").create_bucket(Bucket="config-delivery")
    cfg.put_delivery_channel(DeliveryChannel={"s3BucketName": "config-delivery"})
    (recorder,) = cfg.describe_configuration_recorders()["ConfigurationRecorders"]
    assert recorder["recordingGroup"]["allSupported"] is True
    cfg.start_configuration_recorder(ConfigurationRecorderName="default")
    (status,) = cfg.describe_configuration_recorder_status()["ConfigurationRecordersStatus"]
    assert status["recording"] is True and status["lastStatus"] == "Pending"
    assert error_of(cfg.delete_delivery_channel,
                    DeliveryChannelName="default") == "LastDeliveryChannelDeleteFailedException"
    assert cfg.describe_delivery_channels()["DeliveryChannels"][0]["s3BucketName"] == "config-delivery"

    arn = recorder["arn"]
    cfg.tag_resource(ResourceArn=arn, Tags=[{"Key": "a", "Value": "1"}, {"Key": "b", "Value": "2"}])
    cfg.untag_resource(ResourceArn=arn, TagKeys=["a"])
    assert cfg.list_tags_for_resource(ResourceArn=arn)["Tags"] == [{"Key": "b", "Value": "2"}]

    cfg.put_retention_configuration(RetentionPeriodInDays=90)
    assert cfg.describe_retention_configurations()["RetentionConfigurations"][0]["RetentionPeriodInDays"] == 90
    cfg.delete_retention_configuration(RetentionConfigurationName="default")

    cfg.stop_configuration_recorder(ConfigurationRecorderName="default")
    cfg.delete_delivery_channel(DeliveryChannelName="default")
    cfg.delete_configuration_recorder(ConfigurationRecorderName="default")
    assert cfg.describe_configuration_recorders()["ConfigurationRecorders"] == []


def test_custom_rule_evaluation(sandbox):
    cfg, lam = recording(sandbox), client(sandbox, "lambda")
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        z.writestr("app.py", "def handler(event, context):\n    return {}\n")
    function = lam.create_function(FunctionName="config-check", Runtime="python3.12", Role=ROLE,
                                   Handler="app.handler", Code={"ZipFile": buf.getvalue()})["FunctionArn"]
    rule = {"ConfigRuleName": "custom", "InputParameters": json.dumps({"max": "1"}),
            "Source": {"Owner": "CUSTOM_LAMBDA", "SourceIdentifier": function,
                       "SourceDetails": [{"EventSource": "aws.config", "MessageType": "ScheduledNotification"}]}}
    cfg.put_config_rule(ConfigRule=rule)
    cfg.put_config_rule(ConfigRule={"ConfigRuleName": "managed",
                                    "Source": {"Owner": "AWS", "SourceIdentifier": "S3_BUCKET_VERSIONING_ENABLED"}})
    assert [r["ConfigRuleName"] for r in cfg.describe_config_rules()["ConfigRules"]] == ["custom", "managed"]
    assert error_of(cfg.start_config_rules_evaluation,
                    ConfigRuleNames=["managed"]) == "InvalidParameterValueException"
    cfg.start_config_rules_evaluation(ConfigRuleNames=["custom"])

    sid = sandbox[1]["id"]
    url = f"{sandbox[0]}/_mcle/invocations?service=lambda&name=config-check&sandbox={sid}"
    deadline = time.time() + 20
    while not (rows := json.load(urllib.request.urlopen(url))):
        assert time.time() < deadline
        time.sleep(0.05)
    event = rows[0]["payload"]
    event = json.loads(event) if isinstance(event, str) else event
    assert json.loads(event["ruleParameters"]) == {"max": "1"}

    evaluations = [{"ComplianceResourceType": "AWS::S3::Bucket", "ComplianceResourceId": name,
                    "ComplianceType": verdict, "OrderingTimestamp": time.time()}
                   for name, verdict in (("good", "COMPLIANT"), ("bad", "NON_COMPLIANT"))]
    assert error_of(cfg.put_evaluations, Evaluations=evaluations,
                    ResultToken="nope") == "InvalidResultTokenException"
    assert cfg.put_evaluations(Evaluations=evaluations, ResultToken=event["resultToken"])["FailedEvaluations"] == []
    found = {c["ConfigRuleName"]: c["Compliance"]["ComplianceType"]
             for c in cfg.describe_compliance_by_config_rule()["ComplianceByConfigRules"]}
    assert found == {"custom": "NON_COMPLIANT", "managed": "INSUFFICIENT_DATA"}
    (result,) = cfg.get_compliance_details_by_config_rule(
        ConfigRuleName="custom", ComplianceTypes=["NON_COMPLIANT"])["EvaluationResults"]
    assert result["EvaluationResultIdentifier"]["EvaluationResultQualifier"]["ResourceId"] == "bad"
    cfg.delete_config_rule(ConfigRuleName="custom")
    assert error_of(cfg.get_compliance_details_by_config_rule,
                    ConfigRuleName="custom") == "NoSuchConfigRuleException"


def test_aggregators(sandbox):
    cfg = client(sandbox, "config")
    source = [{"AccountIds": ["000000000000"], "AllAwsRegions": True}]
    made = cfg.put_configuration_aggregator(ConfigurationAggregatorName="all", AccountAggregationSources=source,
                                            Tags=[{"Key": "k", "Value": "v"}])["ConfigurationAggregator"]
    assert cfg.describe_configuration_aggregators()["ConfigurationAggregators"][0]["ConfigurationAggregatorName"] == "all"
    assert cfg.list_tags_for_resource(ResourceArn=made["ConfigurationAggregatorArn"])["Tags"]
    cfg.delete_configuration_aggregator(ConfigurationAggregatorName="all")
    assert error_of(cfg.describe_configuration_aggregators,
                    ConfigurationAggregatorNames=["all"]) == "NoSuchConfigurationAggregatorException"

    cfg.put_aggregation_authorization(AuthorizedAccountId="111122223333", AuthorizedAwsRegion="eu-west-1")
    (auth,) = cfg.describe_aggregation_authorizations()["AggregationAuthorizations"]
    assert auth["AggregationAuthorizationArn"].endswith("/111122223333/eu-west-1")
    cfg.delete_aggregation_authorization(AuthorizedAccountId="111122223333", AuthorizedAwsRegion="eu-west-1")
    assert cfg.describe_aggregation_authorizations()["AggregationAuthorizations"] == []


def test_custom_resources(sandbox):
    cfg = client(sandbox, "config")
    item = {"ResourceType": "Acme::Widget::Gadget", "SchemaVersionId": "1", "ResourceId": "g1"}
    assert error_of(cfg.put_resource_config, Configuration="{}", **item) == "NoRunningConfigurationRecorderException"
    recording(sandbox)
    cfg.put_resource_config(Configuration='{"size": 1}', ResourceName="one", **item)
    cfg.put_resource_config(Configuration='{"size": 2}', ResourceName="one", **item)
    history = cfg.get_resource_config_history(resourceType=item["ResourceType"], resourceId="g1")
    assert [json.loads(i["configuration"])["size"] for i in history["configurationItems"]] == [2, 1]
    assert cfg.list_discovered_resources(resourceType=item["ResourceType"])["resourceIdentifiers"][0]["resourceId"] == "g1"
    assert error_of(cfg.list_discovered_resources, resourceType="AWS::S3::Bucket") == "ValidationException"
    got = cfg.batch_get_resource_config(resourceKeys=[{"resourceType": item["ResourceType"], "resourceId": "g1"},
                                                      {"resourceType": item["ResourceType"], "resourceId": "no"}])
    assert len(got["baseConfigurationItems"]) == 1 and len(got["unprocessedResourceKeys"]) == 1
    cfg.delete_resource_config(ResourceType=item["ResourceType"], ResourceId="g1")
    assert cfg.list_discovered_resources(resourceType=item["ResourceType"])["resourceIdentifiers"] == []
