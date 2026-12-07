# verifies(L2): aws/logs: CreateLogGroup, DescribeLogGroups, DeleteLogGroup, PutRetentionPolicy
# verifies(L2): aws/logs: CreateLogStream, DeleteLogStream, DescribeLogStreams, PutLogEvents, GetLogEvents, FilterLogEvents
# verifies(L2): aws/logs: PutMetricFilter, DescribeMetricFilters, DeleteMetricFilter, TestMetricFilter
# verifies(L2): aws/cloudwatch: PutMetricData, GetMetricStatistics, GetMetricData, ListMetrics
# verifies(L2): aws/cloudwatch: PutMetricAlarm, DescribeAlarms, SetAlarmState, DescribeAlarmHistory
# verifies(L1): aws/cloudwatch: DescribeAlarmsForMetric, EnableAlarmActions, DisableAlarmActions
"""Logs, metrics and alarms on the telemetry engine."""
import datetime as dt
import json
import time

import boto3
import botocore.session
import pytest


def client(sandbox, name, protocol=None):
    url, sb = sandbox
    session = botocore.session.get_session()
    if protocol:
        loader = session.get_component("data_loader")
        load = loader.load_service_model

        def forced(service, type_name, api_version=None):
            model = load(service, type_name, api_version)
            if service == name and type_name == "service-2":
                model["metadata"]["protocol"] = protocol
                model["metadata"]["protocols"] = [protocol]
            return model

        loader.load_service_model = forced
    return boto3.Session(botocore_session=session).client(
        name, endpoint_url=url, region_name="us-east-1",
        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def now_ms():
    return int(time.time() * 1000)


def test_log_events(sandbox):
    logs = client(sandbox, "logs")
    logs.create_log_group(logGroupName="/app/web")
    logs.create_log_stream(logGroupName="/app/web", logStreamName="a")
    logs.create_log_stream(logGroupName="/app/web", logStreamName="b")
    with pytest.raises(logs.exceptions.ResourceAlreadyExistsException):
        logs.create_log_stream(logGroupName="/app/web", logStreamName="a")
    t = now_ms()
    logs.put_log_events(logGroupName="/app/web", logStreamName="a", logEvents=[
        {"timestamp": t, "message": "GET /x 200 12"},
        {"timestamp": t + 1, "message": "GET /y 500 40"},
        {"timestamp": t + 2, "message": json.dumps({"level": "ERROR", "ms": 7})},
    ])
    logs.put_log_events(logGroupName="/app/web", logStreamName="b",
                        logEvents=[{"timestamp": t + 3, "message": "POST /z 500 3"}])
    with pytest.raises(logs.exceptions.ResourceNotFoundException):
        logs.put_log_events(logGroupName="/app/web", logStreamName="nope",
                            logEvents=[{"timestamp": t, "message": "x"}])

    got = logs.get_log_events(logGroupName="/app/web", logStreamName="a", startFromHead=True, limit=2)
    assert [e["message"] for e in got["events"]] == ["GET /x 200 12", "GET /y 500 40"]
    rest = logs.get_log_events(logGroupName="/app/web", logStreamName="a",
                               nextToken=got["nextForwardToken"])
    assert len(rest["events"]) == 1

    streams = logs.describe_log_streams(logGroupName="/app/web")["logStreams"]
    assert [s["logStreamName"] for s in streams] == ["a", "b"]
    assert streams[0]["lastEventTimestamp"] == t + 2
    assert streams[0]["arn"].endswith(":log-group:/app/web:log-stream:a")

    hits = logs.filter_log_events(logGroupName="/app/web", filterPattern="500")["events"]
    assert [(e["logStreamName"], e["message"]) for e in hits] == [
        ("a", "GET /y 500 40"), ("b", "POST /z 500 3")]
    hits = logs.filter_log_events(logGroupName="/app/web", filterPattern='{ $.level = "ERROR" }')
    assert len(hits["events"]) == 1
    hits = logs.filter_log_events(logGroupName="/app/web", logStreamNames=["b"],
                                  filterPattern="[verb, path, status=5*, ms]")
    assert [e["message"] for e in hits["events"]] == ["POST /z 500 3"]
    page = logs.filter_log_events(logGroupName="/app/web", limit=1)
    assert len(page["events"]) == 1 and "nextToken" in page

    test = logs.test_metric_filter(filterPattern="[verb, path, status, ms]",
                                   logEventMessages=["GET / 200 5", "bad"])
    assert test["matches"] == [{"eventNumber": 1, "eventMessage": "GET / 200 5",
                                "extractedValues": {"$verb": "GET", "$path": "/", "$status": "200", "$ms": "5"}}]

    logs.delete_log_stream(logGroupName="/app/web", logStreamName="b")
    assert len(logs.describe_log_streams(logGroupName="/app/web")["logStreams"]) == 1
    logs.delete_log_group(logGroupName="/app/web")
    assert logs.describe_log_groups()["logGroups"] == []


def test_metric_filter_feeds_cloudwatch(sandbox):
    logs = client(sandbox, "logs")
    cw = client(sandbox, "cloudwatch")
    logs.create_log_group(logGroupName="g")
    logs.create_log_stream(logGroupName="g", logStreamName="s")
    logs.put_metric_filter(
        logGroupName="g", filterName="latency", filterPattern="[verb, path, status, ms]",
        metricTransformations=[{"metricName": "Latency", "metricNamespace": "App",
                                "metricValue": "$ms", "dimensions": {"Status": "$status"}}])
    assert logs.describe_metric_filters(logGroupName="g")["metricFilters"][0]["filterName"] == "latency"
    t = now_ms()
    logs.put_log_events(logGroupName="g", logStreamName="s", logEvents=[
        {"timestamp": t, "message": "GET / 200 10"},
        {"timestamp": t, "message": "GET / 200 30"},
        {"timestamp": t, "message": "GET / 500 99"},
    ])
    metrics = cw.list_metrics(Namespace="App")["Metrics"]
    assert sorted(m["Dimensions"][0]["Value"] for m in metrics) == ["200", "500"]
    now = dt.datetime.now(dt.timezone.utc)
    stats = cw.get_metric_statistics(
        Namespace="App", MetricName="Latency", Dimensions=[{"Name": "Status", "Value": "200"}],
        StartTime=now - dt.timedelta(minutes=5), EndTime=now + dt.timedelta(minutes=1),
        Period=3600, Statistics=["Average", "SampleCount"])
    assert [(p["Average"], p["SampleCount"]) for p in stats["Datapoints"]] == [(20.0, 2.0)]
    logs.delete_metric_filter(logGroupName="g", filterName="latency")
    assert logs.describe_metric_filters(logGroupName="g")["metricFilters"] == []


@pytest.mark.parametrize("protocol", [None, "query", "json"])
def test_metrics_and_alarms(sandbox, protocol):
    cw = client(sandbox, "cloudwatch", protocol)
    sns = client(sandbox, "sns")
    sqs = client(sandbox, "sqs")
    topic = sns.create_topic(Name="alerts")["TopicArn"]
    qurl = sqs.create_queue(QueueName="alerts")["QueueUrl"]
    qarn = sqs.get_queue_attributes(QueueUrl=qurl, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]
    sns.subscribe(TopicArn=topic, Protocol="sqs", Endpoint=qarn,
                  Attributes={"RawMessageDelivery": "true"})

    with pytest.raises(cw.exceptions.InvalidParameterValueException):
        cw.put_metric_data(Namespace="AWS/EC2", MetricData=[{"MetricName": "x", "Value": 1}])
    dims = [{"Name": "Host", "Value": "h1"}]
    cw.put_metric_alarm(
        AlarmName="cpu-high", Namespace="Sys", MetricName="CPU", Dimensions=dims,
        Statistic="Maximum", Period=60, EvaluationPeriods=1, Threshold=80.0,
        ComparisonOperator="GreaterThanThreshold", AlarmActions=[topic])
    alarm = cw.describe_alarms(AlarmNames=["cpu-high"])["MetricAlarms"][0]
    assert alarm["StateValue"] == "INSUFFICIENT_DATA"

    now = dt.datetime.now(dt.timezone.utc)
    cw.put_metric_data(Namespace="Sys", MetricData=[
        {"MetricName": "CPU", "Dimensions": dims, "Value": 50.0, "Unit": "Percent"},
        {"MetricName": "CPU", "Dimensions": dims, "Values": [70.0, 95.5], "Counts": [1, 2]},
        {"MetricName": "Mem", "Dimensions": dims, "StatisticValues":
            {"SampleCount": 2, "Sum": 10, "Minimum": 4, "Maximum": 6}},
    ])
    alarm = cw.describe_alarms(AlarmNames=["cpu-high"])["MetricAlarms"][0]
    assert alarm["StateValue"] == "ALARM", alarm["StateReason"]
    assert isinstance(alarm["StateUpdatedTimestamp"], dt.datetime)
    assert cw.describe_alarms(StateValue="OK")["MetricAlarms"] == []
    assert [a["AlarmName"] for a in cw.describe_alarms(AlarmNamePrefix="cpu")["MetricAlarms"]] == ["cpu-high"]

    msg = sqs.receive_message(QueueUrl=qurl, WaitTimeSeconds=5)["Messages"][0]
    note = json.loads(msg["Body"])
    assert (note["AlarmName"], note["NewStateValue"], note["OldStateValue"]) == (
        "cpu-high", "ALARM", "INSUFFICIENT_DATA")

    stats = cw.get_metric_statistics(
        Namespace="Sys", MetricName="CPU", Dimensions=dims, Period=3600,
        StartTime=now - dt.timedelta(minutes=5), EndTime=now + dt.timedelta(minutes=5),
        Statistics=["Sum", "SampleCount", "Maximum", "Minimum"], Unit="Percent")["Datapoints"][0]
    assert (stats["Sum"], stats["SampleCount"], stats["Maximum"], stats["Minimum"]) == (311.0, 4.0, 95.5, 50.0)
    p = cw.get_metric_statistics(
        Namespace="Sys", MetricName="CPU", Dimensions=dims, Period=3600,
        StartTime=now - dt.timedelta(minutes=5), EndTime=now + dt.timedelta(minutes=5),
        ExtendedStatistics=["p100"])["Datapoints"][0]
    assert p["ExtendedStatistics"]["p100"] == 95.5

    data = cw.get_metric_data(
        StartTime=now - dt.timedelta(minutes=5), EndTime=now + dt.timedelta(minutes=5),
        MetricDataQueries=[
            {"Id": "cpu", "MetricStat": {"Metric": {"Namespace": "Sys", "MetricName": "CPU", "Dimensions": dims},
                                         "Period": 3600, "Stat": "Sum"}, "ReturnData": False},
            {"Id": "mem", "MetricStat": {"Metric": {"Namespace": "Sys", "MetricName": "Mem", "Dimensions": dims},
                                         "Period": 3600, "Stat": "Sum"}},
            {"Id": "total", "Expression": "cpu + mem", "Label": "Total"},
        ])["MetricDataResults"]
    assert [(r["Id"], r["Label"], r["Values"]) for r in data] == [("mem", "Mem", [10.0]), ("total", "Total", [321.0])]
    assert isinstance(data[0]["Timestamps"][0], dt.datetime)

    names = sorted(m["MetricName"] for m in cw.list_metrics(Namespace="Sys")["Metrics"])
    assert names == ["CPU", "Mem"]
    assert cw.list_metrics(Dimensions=[{"Name": "Host", "Value": "h2"}])["Metrics"] == []

    for_metric = cw.describe_alarms_for_metric(Namespace="Sys", MetricName="CPU", Dimensions=dims)
    assert [a["AlarmName"] for a in for_metric["MetricAlarms"]] == ["cpu-high"]

    cw.disable_alarm_actions(AlarmNames=["cpu-high"])
    assert cw.describe_alarms()["MetricAlarms"][0]["ActionsEnabled"] is False
    cw.set_alarm_state(AlarmName="cpu-high", StateValue="OK", StateReason="manual")
    alarm = cw.describe_alarms()["MetricAlarms"][0]
    assert (alarm["StateValue"], alarm["StateReason"]) == ("OK", "manual")
    cw.enable_alarm_actions(AlarmNames=["cpu-high"])

    hist = cw.describe_alarm_history(AlarmName="cpu-high", HistoryItemType="StateUpdate")["AlarmHistoryItems"]
    assert [h["HistorySummary"] for h in hist] == [
        "Alarm updated from ALARM to OK", "Alarm updated from INSUFFICIENT_DATA to ALARM"]
    assert json.loads(hist[0]["HistoryData"])["newState"]["stateValue"] == "OK"
    actions = cw.describe_alarm_history(AlarmName="cpu-high", HistoryItemType="Action")["AlarmHistoryItems"]
    assert len(actions) == 1
