# verifies(L2): aws/elb: CreateLoadBalancer, DescribeLoadBalancers, DeleteLoadBalancer, CreateLoadBalancerListeners, DeleteLoadBalancerListeners, SetLoadBalancerListenerSSLCertificate, ConfigureHealthCheck, RegisterInstancesWithLoadBalancer, DeregisterInstancesFromLoadBalancer, DescribeInstanceHealth, DescribeAccountLimits
# verifies(L2): aws/elb: ApplySecurityGroupsToLoadBalancer, AttachLoadBalancerToSubnets, DetachLoadBalancerFromSubnets, EnableAvailabilityZonesForLoadBalancer, DisableAvailabilityZonesForLoadBalancer, AddTags, RemoveTags, DescribeTags
# verifies(L2): aws/elb: CreateAppCookieStickinessPolicy, CreateLBCookieStickinessPolicy, CreateLoadBalancerPolicy, DeleteLoadBalancerPolicy, DescribeLoadBalancerPolicies, DescribeLoadBalancerPolicyTypes, SetLoadBalancerPoliciesOfListener, SetLoadBalancerPoliciesForBackendServer, ModifyLoadBalancerAttributes, DescribeLoadBalancerAttributes
import pytest
from botocore.exceptions import ClientError

from test_aws_cloudformation import client, code

HTTP = {"Protocol": "HTTP", "LoadBalancerPort": 80, "InstancePort": 8080}
CERT = "arn:aws:iam::000000000000:server-certificate/web"


def failing(call, expected, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    assert code(e) == expected, (code(e), str(e.value))


def clients(sandbox):
    url, sb = sandbox
    return client(url, "ec2", sb["access_key"]), client(url, "elb", sb["access_key"])


def one(elb, name):
    return elb.describe_load_balancers(LoadBalancerNames=[name])["LoadBalancerDescriptions"][0]


def test_in_a_vpc(sandbox):
    ec2, elb = clients(sandbox)
    vpc = ec2.create_vpc(CidrBlock="10.0.0.0/16")["Vpc"]["VpcId"]
    a = ec2.create_subnet(VpcId=vpc, CidrBlock="10.0.1.0/24", AvailabilityZone="us-east-1a")["Subnet"]["SubnetId"]
    b = ec2.create_subnet(VpcId=vpc, CidrBlock="10.0.2.0/24", AvailabilityZone="us-east-1b")["Subnet"]["SubnetId"]
    group = ec2.create_security_group(GroupName="lb", Description="lb", VpcId=vpc)["GroupId"]
    dns = elb.create_load_balancer(LoadBalancerName="web", Listeners=[HTTP], Subnets=[a],
                                   Tags=[{"Key": "a", "Value": "1"}])["DNSName"]
    assert dns.startswith("web-") and dns.endswith(".elb.amazonaws.com")
    failing(elb.create_load_balancer, "DuplicateLoadBalancerName", LoadBalancerName="web",
            Listeners=[{**HTTP, "LoadBalancerPort": 81}], Subnets=[a])
    made = one(elb, "web")
    assert made["VPCId"] == vpc and made["AvailabilityZones"] == ["us-east-1a"]
    assert made["ListenerDescriptions"][0]["Listener"]["InstanceProtocol"] == "HTTP"
    assert made["HealthCheck"]["Target"] == "TCP:8080" and made["CreatedTime"]

    assert elb.attach_load_balancer_to_subnets(LoadBalancerName="web", Subnets=[b])["Subnets"] == [a, b]
    assert one(elb, "web")["AvailabilityZones"] == ["us-east-1a", "us-east-1b"]
    assert elb.detach_load_balancer_from_subnets(LoadBalancerName="web", Subnets=[a])["Subnets"] == [b]
    assert elb.apply_security_groups_to_load_balancer(LoadBalancerName="web", SecurityGroups=[group])[
        "SecurityGroups"] == [group]
    failing(elb.apply_security_groups_to_load_balancer, "InvalidSecurityGroup", LoadBalancerName="web",
            SecurityGroups=["sg-nope"])
    failing(elb.enable_availability_zones_for_load_balancer, "InvalidConfigurationRequest",
            LoadBalancerName="web", AvailabilityZones=["us-east-1c"])

    check = {"Target": "HTTP:8080/health", "Interval": 10, "Timeout": 5, "UnhealthyThreshold": 2,
             "HealthyThreshold": 3}
    assert elb.configure_health_check(LoadBalancerName="web", HealthCheck=check)["HealthCheck"] == check
    failing(elb.configure_health_check, "ValidationError", LoadBalancerName="web",
            HealthCheck={**check, "Target": "HTTP:8080"})

    instance = ec2.run_instances(ImageId="ami-1", MinCount=1, MaxCount=1, SubnetId=b)["Instances"][0]["InstanceId"]
    failing(elb.register_instances_with_load_balancer, "InvalidInstance", LoadBalancerName="web",
            Instances=[{"InstanceId": "i-nope"}])
    registered = elb.register_instances_with_load_balancer(LoadBalancerName="web",
                                                           Instances=[{"InstanceId": instance}])["Instances"]
    assert registered == [{"InstanceId": instance}]
    assert elb.describe_instance_health(LoadBalancerName="web")["InstanceStates"][0]["State"] == "InService"
    ec2.stop_instances(InstanceIds=[instance])
    assert elb.describe_instance_health(LoadBalancerName="web")["InstanceStates"][0]["State"] == "OutOfService"
    assert elb.deregister_instances_from_load_balancer(
        LoadBalancerName="web", Instances=[{"InstanceId": instance}])["Instances"] == []

    elb.add_tags(LoadBalancerNames=["web"], Tags=[{"Key": "b", "Value": "2"}])
    elb.remove_tags(LoadBalancerNames=["web"], Tags=[{"Key": "a"}])
    assert elb.describe_tags(LoadBalancerNames=["web"])["TagDescriptions"][0]["Tags"] == [{"Key": "b", "Value": "2"}]
    assert elb.describe_account_limits()["Limits"]
    elb.delete_load_balancer(LoadBalancerName="web")
    elb.delete_load_balancer(LoadBalancerName="web")
    failing(one, "LoadBalancerNotFound", elb=elb, name="web")


def test_listeners_policies_and_attributes(sandbox):
    _, elb = clients(sandbox)
    elb.create_load_balancer(LoadBalancerName="old", Listeners=[HTTP], AvailabilityZones=["us-east-1a"])
    assert elb.enable_availability_zones_for_load_balancer(
        LoadBalancerName="old", AvailabilityZones=["us-east-1b"])["AvailabilityZones"] == ["us-east-1a", "us-east-1b"]
    assert elb.disable_availability_zones_for_load_balancer(
        LoadBalancerName="old", AvailabilityZones=["us-east-1a"])["AvailabilityZones"] == ["us-east-1b"]
    secure = {"Protocol": "HTTPS", "LoadBalancerPort": 443, "InstancePort": 8443}
    failing(elb.create_load_balancer_listeners, "CertificateNotFound", LoadBalancerName="old", Listeners=[secure])
    elb.create_load_balancer_listeners(LoadBalancerName="old", Listeners=[{**secure, "SSLCertificateId": CERT}])
    failing(elb.create_load_balancer_listeners, "DuplicateListener", LoadBalancerName="old",
            Listeners=[{**HTTP, "InstancePort": 1}])
    elb.set_load_balancer_listener_ssl_certificate(LoadBalancerName="old", LoadBalancerPort=443,
                                                   SSLCertificateId=CERT + "2")

    elb.create_app_cookie_stickiness_policy(LoadBalancerName="old", PolicyName="app", CookieName="sid")
    elb.create_lb_cookie_stickiness_policy(LoadBalancerName="old", PolicyName="lb", CookieExpirationPeriod=60)
    elb.create_load_balancer_policy(LoadBalancerName="old", PolicyName="proxy",
                                    PolicyTypeName="ProxyProtocolPolicyType",
                                    PolicyAttributes=[{"AttributeName": "ProxyProtocol", "AttributeValue": "true"}])
    failing(elb.create_load_balancer_policy, "PolicyTypeNotFound", LoadBalancerName="old", PolicyName="x",
            PolicyTypeName="Nope")
    elb.set_load_balancer_policies_of_listener(LoadBalancerName="old", LoadBalancerPort=443, PolicyNames=["lb"])
    elb.set_load_balancer_policies_for_backend_server(LoadBalancerName="old", InstancePort=8080,
                                                      PolicyNames=["proxy"])
    made = one(elb, "old")
    assert made["Policies"]["AppCookieStickinessPolicies"] == [{"PolicyName": "app", "CookieName": "sid"}]
    assert made["Policies"]["LBCookieStickinessPolicies"][0]["CookieExpirationPeriod"] == 60
    assert made["Policies"]["OtherPolicies"] == ["proxy"]
    assert made["BackendServerDescriptions"] == [{"InstancePort": 8080, "PolicyNames": ["proxy"]}]
    https = [x for x in made["ListenerDescriptions"] if x["Listener"]["LoadBalancerPort"] == 443][0]
    assert https["PolicyNames"] == ["lb"] and https["Listener"]["SSLCertificateId"] == CERT + "2"
    failing(elb.delete_load_balancer_policy, "InvalidConfigurationRequest", LoadBalancerName="old", PolicyName="lb")
    elb.delete_load_balancer_policy(LoadBalancerName="old", PolicyName="app")
    assert [p["PolicyName"] for p in elb.describe_load_balancer_policies(LoadBalancerName="old")[
        "PolicyDescriptions"]] == ["lb", "proxy"]
    assert elb.describe_load_balancer_policies()["PolicyDescriptions"]
    assert len(elb.describe_load_balancer_policy_types()["PolicyTypeDescriptions"]) == 6
    elb.delete_load_balancer_listeners(LoadBalancerName="old", LoadBalancerPorts=[443])
    assert len(one(elb, "old")["ListenerDescriptions"]) == 1

    assert not elb.describe_load_balancer_attributes(LoadBalancerName="old")[
        "LoadBalancerAttributes"]["CrossZoneLoadBalancing"]["Enabled"]
    changed = elb.modify_load_balancer_attributes(LoadBalancerName="old", LoadBalancerAttributes={
        "CrossZoneLoadBalancing": {"Enabled": True}, "ConnectionSettings": {"IdleTimeout": 120},
        "ConnectionDraining": {"Enabled": True, "Timeout": 30}})["LoadBalancerAttributes"]
    assert changed["CrossZoneLoadBalancing"]["Enabled"] and changed["ConnectionSettings"]["IdleTimeout"] == 120
    failing(elb.modify_load_balancer_attributes, "InvalidConfigurationRequest", LoadBalancerName="old",
            LoadBalancerAttributes={"ConnectionSettings": {"IdleTimeout": 4001}})
