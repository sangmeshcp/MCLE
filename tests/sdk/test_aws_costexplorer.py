# verifies(L2): aws/costexplorer: CreateCostCategoryDefinition, DescribeCostCategoryDefinition, UpdateCostCategoryDefinition, DeleteCostCategoryDefinition, ListCostCategoryDefinitions
# verifies(L2): aws/costexplorer: CreateAnomalyMonitor, GetAnomalyMonitors, UpdateAnomalyMonitor, DeleteAnomalyMonitor, GetAnomalies
# verifies(L2): aws/costexplorer: CreateAnomalySubscription, GetAnomalySubscriptions, UpdateAnomalySubscription, DeleteAnomalySubscription
# verifies(L2): aws/costexplorer: TagResource, UntagResource, ListTagsForResource
# verifies(L1): aws/costexplorer: GetCostAndUsage, GetCostAndUsageWithResources, GetCostForecast, GetUsageForecast, GetDimensionValues, GetTags
import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError


def client(sandbox):
    url, sb = sandbox
    return boto3.client("ce", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x",
                        config=Config(retries={"max_attempts": 1}))


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_categories_monitors_and_subscriptions(sandbox):
    c = client(sandbox)
    rules = [{"Value": "a", "Rule": {"Dimensions": {"Key": "SERVICE", "Values": ["x"]}}}]
    version = "CostCategoryExpression.v1"
    arn = c.create_cost_category_definition(Name="team", RuleVersion=version, Rules=rules,
                                            ResourceTags=[{"Key": "a", "Value": "1"}])["CostCategoryArn"]
    assert code(c.create_cost_category_definition, Name="team", RuleVersion=version,
                Rules=rules) == "ValidationException"
    assert code(c.create_cost_category_definition, Name="bad", RuleVersion=version,
                Rules=[{"Value": "a", "Rule": {}}]) == "ValidationException"
    c.update_cost_category_definition(CostCategoryArn=arn, RuleVersion=version, Rules=rules, DefaultValue="z")
    assert c.describe_cost_category_definition(CostCategoryArn=arn)["CostCategory"]["DefaultValue"] == "z"
    assert c.list_cost_category_definitions()["CostCategoryReferences"][0]["NumberOfRules"] == 1
    c.tag_resource(ResourceArn=arn, ResourceTags=[{"Key": "b", "Value": "2"}])
    c.untag_resource(ResourceArn=arn, ResourceTagKeys=["a"])
    assert c.list_tags_for_resource(ResourceArn=arn)["ResourceTags"] == [{"Key": "b", "Value": "2"}]

    monitor = c.create_anomaly_monitor(AnomalyMonitor={
        "MonitorName": "m", "MonitorType": "DIMENSIONAL", "MonitorDimension": "SERVICE"})["MonitorArn"]
    assert code(c.create_anomaly_monitor, AnomalyMonitor={
        "MonitorName": "n", "MonitorType": "DIMENSIONAL",
        "MonitorDimension": "SERVICE"}) == "LimitExceededException"
    c.update_anomaly_monitor(MonitorArn=monitor, MonitorName="m2")
    assert c.get_anomaly_monitors()["AnomalyMonitors"][0]["MonitorName"] == "m2"
    wanted = {"SubscriptionName": "s", "MonitorArnList": [monitor], "Frequency": "DAILY",
              "Threshold": 10.0, "Subscribers": [{"Type": "EMAIL", "Address": "a@example.com"}]}
    assert code(c.create_anomaly_subscription,
                AnomalySubscription=dict(wanted, Frequency="IMMEDIATE")) == "ValidationException"
    sub = c.create_anomaly_subscription(AnomalySubscription=wanted)["SubscriptionArn"]
    c.update_anomaly_subscription(SubscriptionArn=sub, Frequency="WEEKLY")
    got = c.get_anomaly_subscriptions(MonitorArn=monitor)["AnomalySubscriptions"]
    assert got[0]["Frequency"] == "WEEKLY"
    assert c.get_anomalies(MonitorArn=monitor, DateInterval={"StartDate": "2026-01-01"})["Anomalies"] == []

    period = {"Start": "2026-01-01", "End": "2026-02-01"}
    assert code(c.get_cost_and_usage, TimePeriod=period, Granularity="MONTHLY",
                Metrics=["UnblendedCost"]) == "DataUnavailableException"
    assert code(c.get_cost_and_usage_with_resources, TimePeriod=period, Granularity="DAILY",
                Filter={"Dimensions": {"Key": "SERVICE", "Values": ["x"]}}) == "DataUnavailableException"
    assert code(c.get_cost_forecast, TimePeriod=period, Granularity="MONTHLY",
                Metric="UNBLENDED_COST") == "DataUnavailableException"
    assert code(c.get_usage_forecast, TimePeriod=period, Granularity="MONTHLY",
                Metric="USAGE_QUANTITY") == "DataUnavailableException"
    assert code(c.get_dimension_values, TimePeriod=period, Dimension="SERVICE") == "DataUnavailableException"
    assert code(c.get_tags, TimePeriod=period) == "DataUnavailableException"

    c.delete_anomaly_subscription(SubscriptionArn=sub)
    c.delete_anomaly_monitor(MonitorArn=monitor)
    assert code(c.delete_anomaly_monitor, MonitorArn=monitor) == "UnknownMonitorException"
    c.delete_cost_category_definition(CostCategoryArn=arn)
    assert code(c.describe_cost_category_definition, CostCategoryArn=arn) == "ResourceNotFoundException"
