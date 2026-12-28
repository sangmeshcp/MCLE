# verifies(L2): aws/elbv2: ModifyListener, ModifyTargetGroup, ModifyRule, SetRulePriorities
# verifies(L2): aws/elbv2: SetSecurityGroups, SetSubnets, SetIpAddressType, DescribeAccountLimits, DescribeSSLPolicies
# verifies(L2): aws/elbv2: AddListenerCertificates, RemoveListenerCertificates, DescribeListenerCertificates
# verifies(L2): aws/elbv2: CreateTrustStore, DescribeTrustStores, ModifyTrustStore, DeleteTrustStore, DescribeTrustStoreAssociations
import uuid

from test_aws_cognito import client, error, url  # noqa: F401
from test_aws_iam_resources import arn, user

PEM = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n"


def forward(group):
    return [{"Type": "forward", "TargetGroupArn": group}]


def test_modify_certificates_and_trust_stores(mcle):
    elb, ec2, s3 = client(mcle, "elbv2"), client(mcle, "ec2"), client(mcle, "s3")
    vpc = ec2.create_vpc(CidrBlock="10.7.0.0/16")["Vpc"]["VpcId"]
    subnets = [ec2.create_subnet(VpcId=vpc, CidrBlock=f"10.7.{n}.0/24")["Subnet"]["SubnetId"] for n in (1, 2, 3)]
    name = f"e{uuid.uuid4().hex[:8]}"
    lb = elb.create_load_balancer(Name=name, Subnets=subnets[:2])["LoadBalancers"][0]["LoadBalancerArn"]
    group = elb.create_target_group(Name=name, Protocol="HTTP", Port=80, VpcId=vpc)["TargetGroups"][0]
    other = elb.create_target_group(Name=name + "b", Protocol="HTTP", Port=80, VpcId=vpc)["TargetGroups"][0]
    listener = elb.create_listener(LoadBalancerArn=lb, Protocol="HTTPS", Port=443,
                                   Certificates=[{"CertificateArn": "arn:default"}],
                                   DefaultActions=forward(group["TargetGroupArn"]))["Listeners"][0]["ListenerArn"]

    changed = elb.modify_listener(ListenerArn=listener, Port=8443,
                                  DefaultActions=forward(other["TargetGroupArn"]))["Listeners"][0]
    assert changed["Port"] == 8443
    [default] = elb.describe_rules(ListenerArn=listener)["Rules"]
    assert default["Actions"][0]["TargetGroupArn"] == other["TargetGroupArn"]
    healthy = elb.modify_target_group(TargetGroupArn=group["TargetGroupArn"], HealthCheckPath="/up",
                                      Matcher={"HttpCode": "204"})["TargetGroups"][0]
    assert (healthy["HealthCheckPath"], healthy["Matcher"]) == ("/up", {"HttpCode": "204"})

    condition = [{"Field": "path-pattern", "Values": ["/a"]}]
    rules = [elb.create_rule(ListenerArn=listener, Priority=p, Conditions=condition,
                             Actions=forward(group["TargetGroupArn"]))["Rules"][0]["RuleArn"] for p in (10, 20)]
    edited = elb.modify_rule(RuleArn=rules[0], Conditions=[{"Field": "path-pattern", "Values": ["/b"]}])
    assert edited["Rules"][0]["Conditions"][0]["Values"] == ["/b"]
    assert error(elb.set_rule_priorities,
                 RulePriorities=[{"RuleArn": rules[0], "Priority": 20}]) == "PriorityInUse"
    swapped = elb.set_rule_priorities(RulePriorities=[{"RuleArn": rules[0], "Priority": 20},
                                                      {"RuleArn": rules[1], "Priority": 10}])["Rules"]
    assert [r["Priority"] for r in swapped] == ["20", "10"]
    assert error(elb.set_rule_priorities, RulePriorities=[
        {"RuleArn": default["RuleArn"], "Priority": 5}]) == "OperationNotPermitted"

    assert elb.set_security_groups(LoadBalancerArn=lb, SecurityGroups=["sg-1"])["SecurityGroupIds"] == ["sg-1"]
    zones = elb.set_subnets(LoadBalancerArn=lb, Subnets=subnets[1:])["AvailabilityZones"]
    assert [z["SubnetId"] for z in zones] == subnets[1:]
    assert elb.set_ip_address_type(LoadBalancerArn=lb, IpAddressType="dualstack")["IpAddressType"] == "dualstack"
    described = elb.describe_load_balancers(LoadBalancerArns=[lb])["LoadBalancers"][0]
    assert (described["SecurityGroups"], described["IpAddressType"]) == (["sg-1"], "dualstack")

    elb.add_listener_certificates(ListenerArn=listener, Certificates=[{"CertificateArn": "arn:sni"}])
    certs = elb.describe_listener_certificates(ListenerArn=listener)["Certificates"]
    assert [(c["CertificateArn"], c["IsDefault"]) for c in certs] == [("arn:default", True), ("arn:sni", False)]
    elb.remove_listener_certificates(ListenerArn=listener, Certificates=[{"CertificateArn": "arn:sni"}])
    assert len(elb.describe_listener_certificates(ListenerArn=listener)["Certificates"]) == 1

    assert any(x["Name"] == "target-groups" for x in elb.describe_account_limits()["Limits"])
    policy = elb.describe_ssl_policies(Names=["ELBSecurityPolicy-TLS13-1-2-2021-06"])["SslPolicies"][0]
    assert policy["SslProtocols"] == ["TLSv1.2", "TLSv1.3"]
    assert error(elb.describe_ssl_policies, Names=["nope"]) == "SSLPolicyNotFound"

    bucket = f"b{uuid.uuid4().hex[:10]}"
    s3.create_bucket(Bucket=bucket)
    s3.put_object(Bucket=bucket, Key="ca.pem", Body=PEM * 2)
    s3.put_object(Bucket=bucket, Key="bad", Body="x")
    args = dict(CaCertificatesBundleS3Bucket=bucket, CaCertificatesBundleS3Key="ca.pem")
    store = elb.create_trust_store(Name=name, **args)["TrustStores"][0]
    assert store["NumberOfCaCertificates"] == 2 and store["Status"] == "ACTIVE"
    assert error(elb.create_trust_store, Name=name, **args) == "DuplicateTrustStoreName"
    elb.add_tags(ResourceArns=[store["TrustStoreArn"]], Tags=[{"Key": "a", "Value": "1"}])
    [described] = elb.describe_tags(ResourceArns=[store["TrustStoreArn"]])["TagDescriptions"]
    assert described["Tags"] == [{"Key": "a", "Value": "1"}]
    assert error(elb.create_trust_store, Name="z" + name, CaCertificatesBundleS3Bucket=bucket,
                 CaCertificatesBundleS3Key="bad") == "InvalidCaCertificatesBundle"
    target = store["TrustStoreArn"]
    elb.modify_listener(ListenerArn=listener, MutualAuthentication={"Mode": "verify", "TrustStoreArn": target})
    assert elb.describe_trust_store_associations(TrustStoreArn=target)["TrustStoreAssociations"] == [
        {"ResourceArn": listener}]
    assert error(elb.delete_trust_store, TrustStoreArn=target) == "TrustStoreInUse"
    elb.modify_listener(ListenerArn=listener, MutualAuthentication={"Mode": "off"})
    s3.put_object(Bucket=bucket, Key="ca.pem", Body=PEM)
    assert elb.modify_trust_store(TrustStoreArn=target, **args)["TrustStores"][0]["NumberOfCaCertificates"] == 1
    elb.delete_trust_store(TrustStoreArn=target)
    assert error(elb.describe_trust_stores, TrustStoreArns=[target]) == "TrustStoreNotFound"
    # The server is shared with tests that list every bucket.
    for key in ("ca.pem", "bad"):
        s3.delete_object(Bucket=bucket, Key=key)
    s3.delete_bucket(Bucket=bucket)


def test_new_operations_are_authorized(url):
    nobody = client(url, "elbv2", **user(url, ["s3:ListAllMyBuckets"], ["*"]))
    assert error(nobody.describe_account_limits) == "AccessDenied"
    allowed = client(url, "elbv2", **user(url, ["elasticloadbalancing:DescribeAccountLimits"], ["*"]))
    assert allowed.describe_account_limits()["Limits"]
