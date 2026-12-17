# verifies(L2): aws/autoscaling: AttachLoadBalancerTargetGroups, DescribeLoadBalancerTargetGroups, DetachLoadBalancerTargetGroups
# verifies(L2): aws/autoscaling: AttachLoadBalancers, DescribeLoadBalancers, DetachLoadBalancers
# verifies(L2): aws/autoscaling: AttachTrafficSources, DescribeTrafficSources, DetachTrafficSources
import uuid

import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def group(sandbox):
    url, sb = sandbox
    kw = dict(endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"], aws_secret_access_key="x")
    asg, ec2 = boto3.client("autoscaling", **kw), boto3.client("ec2", **kw)
    lt = ec2.create_launch_template(LaunchTemplateName="lt-" + uuid.uuid4().hex[:8],
                                    LaunchTemplateData={"ImageId": "ami-12345678", "InstanceType": "t3.micro"})["LaunchTemplate"]
    name = "g-" + uuid.uuid4().hex[:8]
    asg.create_auto_scaling_group(AutoScalingGroupName=name, LaunchTemplate={"LaunchTemplateId": lt["LaunchTemplateId"]},
                                  MinSize=0, MaxSize=2, AvailabilityZones=["us-east-1a"])
    return asg, name


TG1 = "arn:aws:elasticloadbalancing:us-east-1:000000000000:targetgroup/one/1111111111111111"
TG2 = "arn:aws:elasticloadbalancing:us-east-1:000000000000:targetgroup/two/2222222222222222"


def test_target_group_attachments(group):
    asg, name = group
    asg.attach_load_balancer_target_groups(AutoScalingGroupName=name, TargetGroupARNs=[TG1, TG2])
    got = asg.describe_load_balancer_target_groups(AutoScalingGroupName=name)["LoadBalancerTargetGroups"]
    assert sorted(t["LoadBalancerTargetGroupARN"] for t in got) == [TG1, TG2] and {t["State"] for t in got} == {"InService"}
    asg.attach_load_balancer_target_groups(AutoScalingGroupName=name, TargetGroupARNs=[TG1])
    assert len(asg.describe_load_balancer_target_groups(AutoScalingGroupName=name)["LoadBalancerTargetGroups"]) == 2
    asg.detach_load_balancer_target_groups(AutoScalingGroupName=name, TargetGroupARNs=[TG1])
    assert [t["LoadBalancerTargetGroupARN"] for t in asg.describe_load_balancer_target_groups(AutoScalingGroupName=name)["LoadBalancerTargetGroups"]] == [TG2]
    with pytest.raises(ClientError) as e:
        asg.attach_load_balancer_target_groups(AutoScalingGroupName="missing", TargetGroupARNs=[TG1])
    assert e.value.response["Error"]["Code"] == "ValidationError"


def test_classic_load_balancer_attachments(group):
    asg, name = group
    asg.attach_load_balancers(AutoScalingGroupName=name, LoadBalancerNames=["web", "api"])
    got = asg.describe_load_balancers(AutoScalingGroupName=name)["LoadBalancers"]
    assert sorted(l["LoadBalancerName"] for l in got) == ["api", "web"] and {l["State"] for l in got} == {"InService"}
    asg.detach_load_balancers(AutoScalingGroupName=name, LoadBalancerNames=["web"])
    assert [l["LoadBalancerName"] for l in asg.describe_load_balancers(AutoScalingGroupName=name)["LoadBalancers"]] == ["api"]


def test_traffic_source_attachments(group):
    asg, name = group
    s1 = {"Identifier": TG1, "Type": "elbv2"}
    s2 = {"Identifier": TG2, "Type": "elbv2"}
    asg.attach_traffic_sources(AutoScalingGroupName=name, TrafficSources=[s1, s2])
    got = asg.describe_traffic_sources(AutoScalingGroupName=name)["TrafficSources"]
    assert sorted(t["Identifier"] for t in got) == [TG1, TG2] and {t["Type"] for t in got} == {"elbv2"}
    assert {t["State"] for t in got} == {"InService"}
    asg.detach_traffic_sources(AutoScalingGroupName=name, TrafficSources=[s1])
    assert [t["Identifier"] for t in asg.describe_traffic_sources(AutoScalingGroupName=name)["TrafficSources"]] == [TG2]
