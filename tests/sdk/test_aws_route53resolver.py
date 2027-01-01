# verifies(L2): aws/route53resolver: CreateResolverEndpoint, GetResolverEndpoint, ListResolverEndpoints
# verifies(L2): aws/route53resolver: UpdateResolverEndpoint, DeleteResolverEndpoint, ListResolverEndpointIpAddresses
# verifies(L2): aws/route53resolver: AssociateResolverEndpointIpAddress, DisassociateResolverEndpointIpAddress
# verifies(L2): aws/route53resolver: CreateResolverRule, GetResolverRule, ListResolverRules, UpdateResolverRule
# verifies(L2): aws/route53resolver: DeleteResolverRule, AssociateResolverRule, DisassociateResolverRule
# verifies(L2): aws/route53resolver: GetResolverRuleAssociation, ListResolverRuleAssociations
# verifies(L2): aws/route53resolver: CreateResolverQueryLogConfig, GetResolverQueryLogConfig
# verifies(L2): aws/route53resolver: ListResolverQueryLogConfigs, DeleteResolverQueryLogConfig
# verifies(L2): aws/route53resolver: AssociateResolverQueryLogConfig, DisassociateResolverQueryLogConfig
# verifies(L2): aws/route53resolver: GetResolverQueryLogConfigAssociation, ListResolverQueryLogConfigAssociations
# verifies(L2): aws/route53resolver: CreateFirewallDomainList, GetFirewallDomainList, ListFirewallDomainLists
# verifies(L2): aws/route53resolver: UpdateFirewallDomains, ListFirewallDomains, DeleteFirewallDomainList
# verifies(L2): aws/route53resolver: CreateFirewallRuleGroup, GetFirewallRuleGroup, ListFirewallRuleGroups
# verifies(L2): aws/route53resolver: DeleteFirewallRuleGroup, CreateFirewallRule, UpdateFirewallRule
# verifies(L2): aws/route53resolver: DeleteFirewallRule, ListFirewallRules, AssociateFirewallRuleGroup
# verifies(L2): aws/route53resolver: GetFirewallRuleGroupAssociation, UpdateFirewallRuleGroupAssociation
# verifies(L2): aws/route53resolver: DisassociateFirewallRuleGroup, ListFirewallRuleGroupAssociations
# verifies(L2): aws/route53resolver: GetFirewallConfig, UpdateFirewallConfig, ListFirewallConfigs
# verifies(L2): aws/route53resolver: GetResolverDnssecConfig, UpdateResolverDnssecConfig, ListResolverDnssecConfigs
# verifies(L2): aws/route53resolver: TagResource, UntagResource, ListTagsForResource
import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError


def client(sandbox, name):
    url, sb = sandbox
    return boto3.client(name, endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"],
                        aws_secret_access_key="x", config=Config(retries={"max_attempts": 1}))


def error_of(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def network(sandbox):
    ec2 = client(sandbox, "ec2")
    vpc = ec2.create_vpc(CidrBlock="10.1.0.0/16")["Vpc"]["VpcId"]
    subnets = [ec2.create_subnet(VpcId=vpc, CidrBlock=f"10.1.{n}.0/24")["Subnet"]["SubnetId"] for n in (1, 2)]
    return vpc, subnets


def test_endpoints_and_rules(sandbox):
    r = client(sandbox, "route53resolver")
    vpc, (a, b) = network(sandbox)
    made = r.create_resolver_endpoint(CreatorRequestId="e1", Name="out", Direction="OUTBOUND",
                                      SecurityGroupIds=["sg-1"], IpAddresses=[{"SubnetId": a}, {"SubnetId": b}],
                                      Tags=[{"Key": "k", "Value": "v"}])["ResolverEndpoint"]
    eid = made["Id"]
    assert made["HostVPCId"] == vpc and made["IpAddressCount"] == 2 and made["Status"] == "OPERATIONAL"
    ips = r.list_resolver_endpoint_ip_addresses(ResolverEndpointId=eid)["IpAddresses"]
    assert sorted(i["Ip"] for i in ips) == ["10.1.1.4", "10.1.2.4"]
    assert error_of(r.create_resolver_endpoint, CreatorRequestId="e1", Direction="OUTBOUND", SecurityGroupIds=["sg-1"],
                    IpAddresses=[{"SubnetId": a}, {"SubnetId": b}]) == "ResourceExistsException"
    assert error_of(r.create_resolver_endpoint, CreatorRequestId="e2", Direction="INBOUND", SecurityGroupIds=["sg-1"],
                    IpAddresses=[{"SubnetId": "subnet-none"}, {"SubnetId": b}]) == "InvalidParameterException"
    assert r.associate_resolver_endpoint_ip_address(
        ResolverEndpointId=eid, IpAddress={"SubnetId": a, "Ip": "10.1.1.9"})["ResolverEndpoint"]["IpAddressCount"] == 3
    r.disassociate_resolver_endpoint_ip_address(ResolverEndpointId=eid, IpAddress={"SubnetId": a, "Ip": "10.1.1.9"})
    assert error_of(r.disassociate_resolver_endpoint_ip_address, ResolverEndpointId=eid,
                    IpAddress={"IpId": ips[0]["IpId"]}) == "InvalidRequestException"
    assert r.update_resolver_endpoint(ResolverEndpointId=eid, Name="renamed")["ResolverEndpoint"]["Name"] == "renamed"
    assert r.get_resolver_endpoint(ResolverEndpointId=eid)["ResolverEndpoint"]["Name"] == "renamed"
    found = r.list_resolver_endpoints(Filters=[{"Name": "Direction", "Values": ["INBOUND"]}])
    assert found["ResolverEndpoints"] == []

    rule = r.create_resolver_rule(CreatorRequestId="r1", RuleType="FORWARD", DomainName="corp.example",
                                  ResolverEndpointId=eid, TargetIps=[{"Ip": "192.0.2.1"}])["ResolverRule"]
    rid = rule["Id"]
    assert rule["DomainName"] == "corp.example." and rule["TargetIps"][0]["Port"] == 53
    assert error_of(r.create_resolver_rule, CreatorRequestId="r2", RuleType="FORWARD",
                    DomainName="x.example") == "InvalidParameterException"
    assert error_of(r.delete_resolver_endpoint, ResolverEndpointId=eid) == "InvalidRequestException"
    r.update_resolver_rule(ResolverRuleId=rid, Config={"TargetIps": [{"Ip": "192.0.2.2"}]})
    assert r.get_resolver_rule(ResolverRuleId=rid)["ResolverRule"]["TargetIps"][0]["Ip"] == "192.0.2.2"
    link = r.associate_resolver_rule(ResolverRuleId=rid, VPCId=vpc)["ResolverRuleAssociation"]
    assert r.get_resolver_rule_association(
        ResolverRuleAssociationId=link["Id"])["ResolverRuleAssociation"]["Status"] == "COMPLETE"
    assert r.list_resolver_rule_associations(
        Filters=[{"Name": "VPCId", "Values": [vpc]}])["ResolverRuleAssociations"][0]["ResolverRuleId"] == rid
    assert error_of(r.delete_resolver_rule, ResolverRuleId=rid) == "ResourceInUseException"
    r.disassociate_resolver_rule(ResolverRuleId=rid, VPCId=vpc)
    assert len(r.list_resolver_rules()["ResolverRules"]) == 1
    r.delete_resolver_rule(ResolverRuleId=rid)
    arn = made["Arn"]
    r.tag_resource(ResourceArn=arn, Tags=[{"Key": "x", "Value": "y"}])
    r.untag_resource(ResourceArn=arn, TagKeys=["k"])
    assert r.list_tags_for_resource(ResourceArn=arn)["Tags"] == [{"Key": "x", "Value": "y"}]
    r.delete_resolver_endpoint(ResolverEndpointId=eid)
    assert error_of(r.get_resolver_endpoint, ResolverEndpointId=eid) == "ResourceNotFoundException"


def test_query_logging(sandbox):
    r = client(sandbox, "route53resolver")
    client(sandbox, "s3").create_bucket(Bucket="query-logs")
    assert error_of(r.create_resolver_query_log_config, Name="q", CreatorRequestId="a",
                    DestinationArn="arn:aws:s3:::absent") == "ResourceNotFoundException"
    config = r.create_resolver_query_log_config(
        Name="q", CreatorRequestId="a", DestinationArn="arn:aws:s3:::query-logs")["ResolverQueryLogConfig"]
    cid = config["Id"]
    link = r.associate_resolver_query_log_config(
        ResolverQueryLogConfigId=cid, ResourceId="vpc-1")["ResolverQueryLogConfigAssociation"]
    assert r.get_resolver_query_log_config(
        ResolverQueryLogConfigId=cid)["ResolverQueryLogConfig"]["AssociationCount"] == 1
    assert r.get_resolver_query_log_config_association(
        ResolverQueryLogConfigAssociationId=link["Id"])["ResolverQueryLogConfigAssociation"]["Status"] == "ACTIVE"
    assert r.list_resolver_query_log_configs()["TotalCount"] == 1
    assert len(r.list_resolver_query_log_config_associations()["ResolverQueryLogConfigAssociations"]) == 1
    assert error_of(r.delete_resolver_query_log_config, ResolverQueryLogConfigId=cid) == "InvalidRequestException"
    r.disassociate_resolver_query_log_config(ResolverQueryLogConfigId=cid, ResourceId="vpc-1")
    r.delete_resolver_query_log_config(ResolverQueryLogConfigId=cid)


def test_dns_firewall(sandbox):
    r = client(sandbox, "route53resolver")
    domains = r.create_firewall_domain_list(CreatorRequestId="d", Name="bad")["FirewallDomainList"]["Id"]
    r.update_firewall_domains(FirewallDomainListId=domains, Operation="ADD", Domains=["*.bad.test", "worse.test"])
    r.update_firewall_domains(FirewallDomainListId=domains, Operation="REMOVE", Domains=["worse.test"])
    assert r.list_firewall_domains(FirewallDomainListId=domains)["Domains"] == ["*.bad.test."]
    assert r.get_firewall_domain_list(FirewallDomainListId=domains)["FirewallDomainList"]["DomainCount"] == 1
    assert len(r.list_firewall_domain_lists()["FirewallDomainLists"]) == 1

    group = r.create_firewall_rule_group(CreatorRequestId="g", Name="group")["FirewallRuleGroup"]["Id"]
    rule = dict(FirewallRuleGroupId=group, FirewallDomainListId=domains)
    assert error_of(r.create_firewall_rule, CreatorRequestId="a", Name="r", Priority=1, Action="BLOCK",
                    **rule) == "ValidationException"
    r.create_firewall_rule(CreatorRequestId="a", Name="r", Priority=1, Action="BLOCK", BlockResponse="NXDOMAIN", **rule)
    assert r.update_firewall_rule(Action="ALERT", **rule)["FirewallRule"].get("BlockResponse") is None
    assert r.list_firewall_rules(FirewallRuleGroupId=group)["FirewallRules"][0]["Action"] == "ALERT"
    assert r.get_firewall_rule_group(FirewallRuleGroupId=group)["FirewallRuleGroup"]["RuleCount"] == 1
    assert len(r.list_firewall_rule_groups()["FirewallRuleGroups"]) == 1
    assert error_of(r.delete_firewall_domain_list, FirewallDomainListId=domains) == "ConflictException"

    link = r.associate_firewall_rule_group(CreatorRequestId="l", Name="link", FirewallRuleGroupId=group,
                                           VpcId="vpc-1", Priority=101)["FirewallRuleGroupAssociation"]["Id"]
    assert error_of(r.delete_firewall_rule_group, FirewallRuleGroupId=group) == "ConflictException"
    r.update_firewall_rule_group_association(FirewallRuleGroupAssociationId=link, Priority=200)
    got = r.get_firewall_rule_group_association(FirewallRuleGroupAssociationId=link)["FirewallRuleGroupAssociation"]
    assert got["Priority"] == 200
    assert len(r.list_firewall_rule_group_associations(VpcId="vpc-1")["FirewallRuleGroupAssociations"]) == 1
    r.disassociate_firewall_rule_group(FirewallRuleGroupAssociationId=link)
    r.delete_firewall_rule(**rule)
    r.delete_firewall_rule_group(FirewallRuleGroupId=group)
    r.delete_firewall_domain_list(FirewallDomainListId=domains)

    assert r.get_firewall_config(ResourceId="vpc-1")["FirewallConfig"]["FirewallFailOpen"] == "DISABLED"
    r.update_firewall_config(ResourceId="vpc-1", FirewallFailOpen="ENABLED")
    assert r.list_firewall_configs()["FirewallConfigs"][0]["FirewallFailOpen"] == "ENABLED"
    r.update_resolver_dnssec_config(ResourceId="vpc-1", Validation="ENABLE")
    assert r.get_resolver_dnssec_config(ResourceId="vpc-1")["ResolverDNSSECConfig"]["ValidationStatus"] == "ENABLED"
    assert len(r.list_resolver_dnssec_configs()["ResolverDnssecConfigs"]) == 1
