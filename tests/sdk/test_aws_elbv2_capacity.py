# verifies(L2): aws/elbv2: ModifyListenerAttributes, DescribeCapacityReservation, ModifyCapacityReservation
import pytest
from botocore.exceptions import ClientError

from test_aws_cloudformation import client, code


def failing(call, expected, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    assert code(e) == expected, (code(e), str(e.value))


def test_capacity_and_listener_attributes(sandbox):
    url, sb = sandbox
    ec2 = client(url, "ec2", sb["access_key"])
    elb = client(url, "elbv2", sb["access_key"])
    vpc = ec2.create_vpc(CidrBlock="10.0.0.0/16")["Vpc"]["VpcId"]
    subnet = ec2.create_subnet(VpcId=vpc, CidrBlock="10.0.1.0/24")["Subnet"]["SubnetId"]
    lb = elb.create_load_balancer(Name="n", Type="network", Subnets=[subnet])["LoadBalancers"][0]["LoadBalancerArn"]
    group = elb.create_target_group(Name="t", Protocol="TCP", Port=80, VpcId=vpc)["TargetGroups"][0]["TargetGroupArn"]
    listener = elb.create_listener(LoadBalancerArn=lb, Protocol="TCP", Port=80, DefaultActions=[
        {"Type": "forward", "TargetGroupArn": group}])["Listeners"][0]["ListenerArn"]
    changed = elb.modify_listener_attributes(ListenerArn=listener, Attributes=[
        {"Key": "tcp.idle_timeout.seconds", "Value": "120"}])["Attributes"]
    assert changed == [{"Key": "tcp.idle_timeout.seconds", "Value": "120"}]
    assert elb.describe_listener_attributes(ListenerArn=listener)["Attributes"] == changed
    failing(elb.modify_listener_attributes, "InvalidConfigurationRequest", ListenerArn=listener,
            Attributes=[{"Key": "nope", "Value": "1"}])

    assert elb.describe_capacity_reservation(LoadBalancerArn=lb)["DecreaseRequestsRemaining"] == 2
    made = elb.modify_capacity_reservation(LoadBalancerArn=lb, MinimumLoadBalancerCapacity={"CapacityUnits": 100})
    assert made["MinimumLoadBalancerCapacity"]["CapacityUnits"] == 100
    assert made["CapacityReservationState"][0]["State"]["Code"] == "provisioned"
    lower = elb.modify_capacity_reservation(LoadBalancerArn=lb, MinimumLoadBalancerCapacity={"CapacityUnits": 50})
    assert lower["DecreaseRequestsRemaining"] == 1
    reset = elb.modify_capacity_reservation(LoadBalancerArn=lb, ResetCapacityReservation=True)
    assert "MinimumLoadBalancerCapacity" not in reset and reset["DecreaseRequestsRemaining"] == 0
    failing(elb.describe_capacity_reservation, "LoadBalancerNotFound", LoadBalancerArn=lb + "x")
