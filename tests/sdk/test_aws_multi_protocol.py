# verifies(L1): aws/cloudwatch: PutMetricAlarm, DescribeAlarms, DeleteAlarms
"""One service, every protocol its model declares: botocore 1.44 sends CloudWatch as CBOR,
older releases as JSON or query (RFC 0003)."""
import copy

import botocore.session
import pytest
from botocore.exceptions import ClientError


def cloudwatch(mcle, protocol):
    session = botocore.session.get_session()
    loader = session.get_component("data_loader")
    load = loader.load_service_model

    def pinned(service, type_name, api_version=None):
        data = load(service, type_name, api_version)
        if service == "cloudwatch" and type_name == "service-2":
            data = copy.deepcopy(data)
            data["metadata"]["protocol"] = protocol
            data["metadata"]["protocols"] = [protocol]
        return data

    loader.load_service_model = pinned
    return session.create_client("cloudwatch", endpoint_url=mcle, region_name="us-east-1",
                                 aws_access_key_id="AKIDEXAMPLE", aws_secret_access_key="secret")


@pytest.mark.parametrize("protocol", ["smithy-rpc-v2-cbor", "json", "query"])
def test_cloudwatch_alarms_in_each_protocol(mcle, protocol):
    cw = cloudwatch(mcle, protocol)
    assert cw.meta.service_model.protocol == protocol
    name = f"alarm-{protocol}"
    cw.put_metric_alarm(AlarmName=name, MetricName="CPUUtilization", Namespace="AWS/EC2",
                        Statistic="Average", Period=60, EvaluationPeriods=1, Threshold=80.5,
                        ComparisonOperator="GreaterThanThreshold",
                        Dimensions=[{"Name": "InstanceId", "Value": "i-1"}])
    alarm = cw.describe_alarms(AlarmNames=[name])["MetricAlarms"][0]
    assert alarm["Threshold"] == 80.5 and alarm["Period"] == 60
    assert alarm["Dimensions"] == [{"Name": "InstanceId", "Value": "i-1"}]
    assert alarm["StateUpdatedTimestamp"].year >= 2000
    cw.delete_alarms(AlarmNames=[name])
    assert cw.describe_alarms(AlarmNames=[name])["MetricAlarms"] == []
    with pytest.raises(ClientError) as e:
        cw.list_tags_for_resource(ResourceARN=f"arn:aws:cloudwatch:us-east-1:000000000000:alarm:{name}")
    assert e.value.response["Error"]["Code"] == "ResourceNotFound"
