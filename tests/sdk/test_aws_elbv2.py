# verifies(L2): aws/elbv2: CreateLoadBalancer, DescribeLoadBalancers, DeleteLoadBalancer, DescribeLoadBalancerAttributes, ModifyLoadBalancerAttributes
# verifies(L2): aws/elbv2: CreateTargetGroup, DescribeTargetGroups, DeleteTargetGroup, DescribeTargetGroupAttributes, ModifyTargetGroupAttributes
# verifies(L2): aws/elbv2: CreateListener, DescribeListeners, DeleteListener, DescribeListenerAttributes
# verifies(L2): aws/elbv2: DescribeTags, AddTags, RemoveTags
# verifies(L2): aws/elbv2: CreateRule, DescribeRules, DeleteRule
# verifies(L2): aws/elbv2: RegisterTargets, DeregisterTargets, DescribeTargetHealth
import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def elb(sandbox):
    url, sb = sandbox
    return boto3.client("elbv2", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def test_load_balancer(elb):
    lb = elb.create_load_balancer(Name="lb1", Subnets=["subnet-1", "subnet-2"], Type="application",
                                  Tags=[{"Key": "env", "Value": "t"}])["LoadBalancers"][0]
    arn = lb["LoadBalancerArn"]
    assert lb["LoadBalancerName"] == "lb1" and lb["Type"] == "application" and lb["State"]["Code"] == "active"
    assert lb["DNSName"].rsplit(".", 3)[-3:] == ["elb", "amazonaws", "com"]
    assert [x["LoadBalancerArn"] for x in elb.describe_load_balancers(Names=["lb1"])["LoadBalancers"]] == [arn]
    assert [x["LoadBalancerArn"] for x in elb.describe_load_balancers(LoadBalancerArns=[arn])["LoadBalancers"]] == [arn]
    with pytest.raises(ClientError) as e:
        elb.describe_load_balancers(Names=["missing"])
    assert e.value.response["Error"]["Code"] == "LoadBalancerNotFound"

    attrs = {a["Key"]: a["Value"] for a in elb.describe_load_balancer_attributes(LoadBalancerArn=arn)["Attributes"]}
    assert attrs["deletion_protection.enabled"] == "false"
    elb.modify_load_balancer_attributes(LoadBalancerArn=arn, Attributes=[{"Key": "idle_timeout.timeout_seconds", "Value": "120"}])
    attrs = {a["Key"]: a["Value"] for a in elb.describe_load_balancer_attributes(LoadBalancerArn=arn)["Attributes"]}
    assert attrs["idle_timeout.timeout_seconds"] == "120"

    tags = elb.describe_tags(ResourceArns=[arn])["TagDescriptions"][0]["Tags"]
    assert tags == [{"Key": "env", "Value": "t"}]
    elb.add_tags(ResourceArns=[arn], Tags=[{"Key": "team", "Value": "x"}])
    elb.remove_tags(ResourceArns=[arn], TagKeys=["env"])
    assert elb.describe_tags(ResourceArns=[arn])["TagDescriptions"][0]["Tags"] == [{"Key": "team", "Value": "x"}]

    elb.delete_load_balancer(LoadBalancerArn=arn)
    assert elb.describe_load_balancers()["LoadBalancers"] == []


def test_target_groups_listeners_rules(elb):
    lb = elb.create_load_balancer(Name="lb2", Subnets=["subnet-1"])["LoadBalancers"][0]["LoadBalancerArn"]
    tg = elb.create_target_group(Name="tg1", Protocol="HTTP", Port=80, VpcId="vpc-1", TargetType="instance")["TargetGroups"][0]
    tg_arn = tg["TargetGroupArn"]
    assert tg["TargetGroupName"] == "tg1" and tg["Port"] == 80 and tg["HealthCheckPath"] == "/"
    assert [t["TargetGroupArn"] for t in elb.describe_target_groups(Names=["tg1"])["TargetGroups"]] == [tg_arn]
    tg_attrs = {a["Key"]: a["Value"] for a in elb.describe_target_group_attributes(TargetGroupArn=tg_arn)["Attributes"]}
    assert "deregistration_delay.timeout_seconds" in tg_attrs
    elb.modify_target_group_attributes(TargetGroupArn=tg_arn, Attributes=[{"Key": "deregistration_delay.timeout_seconds", "Value": "30"}])
    tg_attrs = {a["Key"]: a["Value"] for a in elb.describe_target_group_attributes(TargetGroupArn=tg_arn)["Attributes"]}
    assert tg_attrs["deregistration_delay.timeout_seconds"] == "30"

    listener = elb.create_listener(LoadBalancerArn=lb, Protocol="HTTP", Port=80,
                                   DefaultActions=[{"Type": "forward", "TargetGroupArn": tg_arn}])["Listeners"][0]
    l_arn = listener["ListenerArn"]
    assert listener["Port"] == 80 and listener["DefaultActions"][0]["TargetGroupArn"] == tg_arn
    assert [x["ListenerArn"] for x in elb.describe_listeners(LoadBalancerArn=lb)["Listeners"]] == [l_arn]
    assert elb.describe_listener_attributes(ListenerArn=l_arn)["Attributes"] is not None

    rule = elb.create_rule(ListenerArn=l_arn, Priority=10,
                           Conditions=[{"Field": "path-pattern", "Values": ["/api/*"]}],
                           Actions=[{"Type": "forward", "TargetGroupArn": tg_arn}])["Rules"][0]
    rules = elb.describe_rules(ListenerArn=l_arn)["Rules"]
    assert {r["Priority"] for r in rules} == {"10", "default"}
    elb.delete_rule(RuleArn=rule["RuleArn"])
    assert {r["Priority"] for r in elb.describe_rules(ListenerArn=l_arn)["Rules"]} == {"default"}

    elb.register_targets(TargetGroupArn=tg_arn, Targets=[{"Id": "i-1", "Port": 80}, {"Id": "i-2"}])
    health = elb.describe_target_health(TargetGroupArn=tg_arn)["TargetHealthDescriptions"]
    assert {h["Target"]["Id"] for h in health} == {"i-1", "i-2"}
    elb.deregister_targets(TargetGroupArn=tg_arn, Targets=[{"Id": "i-1"}])
    health = elb.describe_target_health(TargetGroupArn=tg_arn)["TargetHealthDescriptions"]
    assert {h["Target"]["Id"] for h in health} == {"i-2"}

    elb.delete_listener(ListenerArn=l_arn)
    assert elb.describe_listeners(LoadBalancerArn=lb)["Listeners"] == []
    elb.delete_target_group(TargetGroupArn=tg_arn)
    with pytest.raises(ClientError) as e:
        elb.describe_target_groups(Names=["tg1"])
    assert e.value.response["Error"]["Code"] == "TargetGroupNotFound"


def test_missing_parents_and_default_rule(elb):
    for call, kw, code in [
        (elb.describe_listeners, {"LoadBalancerArn": "arn:aws:elasticloadbalancing:us-east-1:000000000000:loadbalancer/app/x/1"}, "LoadBalancerNotFound"),
        (elb.describe_rules, {"ListenerArn": "arn:aws:elasticloadbalancing:us-east-1:000000000000:listener/app/x/1/2"}, "ListenerNotFound"),
    ]:
        with pytest.raises(ClientError) as e:
            call(**kw)
        assert e.value.response["Error"]["Code"] == code

    lb = elb.create_load_balancer(Name="lbd", Subnets=["subnet-1", "subnet-2"])["LoadBalancers"][0]["LoadBalancerArn"]
    tg = elb.create_target_group(Name="tgd", Protocol="HTTP", Port=80, VpcId="vpc-1")["TargetGroups"][0]["TargetGroupArn"]
    ln = elb.create_listener(LoadBalancerArn=lb, Protocol="HTTP", Port=80,
                             DefaultActions=[{"Type": "forward", "TargetGroupArn": tg}])["Listeners"][0]["ListenerArn"]
    default = elb.describe_rules(ListenerArn=ln)["Rules"][0]
    assert default["IsDefault"] is True
    with pytest.raises(ClientError) as e:
        elb.delete_rule(RuleArn=default["RuleArn"])
    assert e.value.response["Error"]["Code"] == "OperationNotPermitted"
    assert len(elb.describe_rules(ListenerArn=ln)["Rules"]) == 1
