# verifies(L2): aws/servicediscovery: CreateHttpNamespace, CreatePrivateDnsNamespace, CreatePublicDnsNamespace
# verifies(L2): aws/servicediscovery: GetNamespace, ListNamespaces, DeleteNamespace, UpdateHttpNamespace
# verifies(L2): aws/servicediscovery: UpdatePrivateDnsNamespace, UpdatePublicDnsNamespace
# verifies(L2): aws/servicediscovery: CreateService, GetService, ListServices, UpdateService, DeleteService
# verifies(L2): aws/servicediscovery: RegisterInstance, DeregisterInstance, GetInstance, ListInstances
# verifies(L2): aws/servicediscovery: GetInstancesHealthStatus, UpdateInstanceCustomHealthStatus
# verifies(L2): aws/servicediscovery: DiscoverInstances, DiscoverInstancesRevision, GetOperation, ListOperations
# verifies(L2): aws/servicediscovery: TagResource, UntagResource, ListTagsForResource
import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError


def client(sandbox, name):
    url, sb = sandbox
    return boto3.client(name, endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"],
                        aws_secret_access_key="x",
                        config=Config(inject_host_prefix=False, retries={"max_attempts": 1}))


def error_of(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def operation(sd, made):
    op = sd.get_operation(OperationId=made["OperationId"])["Operation"]
    assert op["Status"] == "SUCCESS"
    return op["Targets"]


def records(r53, zone):
    sets = r53.list_resource_record_sets(HostedZoneId=zone)["ResourceRecordSets"]
    return sorted((s["Name"], s["Type"], s["ResourceRecords"][0]["Value"]) for s in sets
                  if s["Type"] not in ("NS", "SOA"))


def test_dns_namespace(sandbox):
    sd, r53 = client(sandbox, "servicediscovery"), client(sandbox, "route53")
    namespace = operation(sd, sd.create_private_dns_namespace(Name="corp.local", Vpc="vpc-1"))["NAMESPACE"]
    assert error_of(sd.create_private_dns_namespace, Name="corp.local", Vpc="vpc-1") == "NamespaceAlreadyExists"
    got = sd.get_namespace(Id=namespace)["Namespace"]
    zone = got["Properties"]["DnsProperties"]["HostedZoneId"]
    assert r53.get_hosted_zone(Id=zone)["HostedZone"]["Config"]["PrivateZone"] is True

    service = sd.create_service(Name="api", NamespaceId=namespace,
                                DnsConfig={"DnsRecords": [{"Type": "A", "TTL": 10}, {"Type": "SRV", "TTL": 10}]},
                                HealthCheckCustomConfig={})["Service"]
    sid = service["Id"]
    assert error_of(sd.create_service, Name="api", NamespaceId=namespace) == "ServiceAlreadyExists"
    assert error_of(sd.register_instance, ServiceId=sid, InstanceId="i1",
                    Attributes={"AWS_INSTANCE_IPV4": "10.0.0.1"}) == "InvalidInput"
    for n in (1, 2):
        operation(sd, sd.register_instance(ServiceId=sid, InstanceId=f"i{n}", Attributes={
            "AWS_INSTANCE_IPV4": f"10.0.0.{n}", "AWS_INSTANCE_PORT": "80", "stage": f"s{n}"}))
    assert records(r53, zone) == [
        ("api.corp.local.", "A", "10.0.0.1"), ("api.corp.local.", "A", "10.0.0.2"),
        ("api.corp.local.", "SRV", "1 1 80 i1.api.corp.local"), ("api.corp.local.", "SRV", "1 1 80 i2.api.corp.local"),
        ("i1.api.corp.local.", "A", "10.0.0.1"), ("i2.api.corp.local.", "A", "10.0.0.2")]
    assert sd.get_service(Id=sid)["Service"]["InstanceCount"] == 2
    assert error_of(sd.delete_service, Id=sid) == "ResourceInUse"
    assert error_of(sd.delete_namespace, Id=namespace) == "ResourceInUse"

    def discover(**kw):
        found = sd.discover_instances(NamespaceName="corp.local", ServiceName="api", **kw)["Instances"]
        return [i["InstanceId"] for i in found]

    assert discover() == ["i1", "i2"]
    assert discover(QueryParameters={"stage": "s2"}) == ["i2"]
    assert discover(OptionalParameters={"stage": "none"}) == ["i1", "i2"]
    before = sd.discover_instances_revision(NamespaceName="corp.local", ServiceName="api")["InstancesRevision"]
    sd.update_instance_custom_health_status(ServiceId=sid, InstanceId="i1", Status="UNHEALTHY")
    assert sd.get_instances_health_status(ServiceId=sid)["Status"] == {"i1": "UNHEALTHY", "i2": "HEALTHY"}
    assert discover() == ["i2"] and discover(HealthStatus="UNHEALTHY") == ["i1"]
    assert sd.discover_instances_revision(NamespaceName="corp.local",
                                          ServiceName="api")["InstancesRevision"] > before
    assert [v for _, t, v in records(r53, zone) if t == "A"] == ["10.0.0.2", "10.0.0.2"]
    sd.update_service(Id=sid, Service={"DnsConfig": {"DnsRecords": [
        {"Type": "A", "TTL": 60}, {"Type": "SRV", "TTL": 60}]}})
    assert len(records(r53, zone)) == 3
    assert sd.get_instance(ServiceId=sid, InstanceId="i2")["Instance"]["Attributes"]["stage"] == "s2"
    assert [i["Id"] for i in sd.list_instances(ServiceId=sid)["Instances"]] == ["i1", "i2"]
    for instance in ("i1", "i2"):
        sd.deregister_instance(ServiceId=sid, InstanceId=instance)
    assert records(r53, zone) == []
    assert error_of(sd.get_instance, ServiceId=sid, InstanceId="i1") == "InstanceNotFound"
    ops = sd.list_operations(Filters=[{"Name": "TYPE", "Values": ["REGISTER_INSTANCE"]}])["Operations"]
    assert len(ops) == 2
    sd.delete_service(Id=sid)
    sd.update_private_dns_namespace(Id=namespace, Namespace={"Description": "d"})
    assert sd.get_namespace(Id=namespace)["Namespace"]["Description"] == "d"
    sd.delete_namespace(Id=namespace)
    assert error_of(r53.get_hosted_zone, Id=zone) == "NoSuchHostedZone"


def test_http_and_public_namespaces(sandbox):
    sd = client(sandbox, "servicediscovery")
    http = operation(sd, sd.create_http_namespace(Name="apps", Tags=[{"Key": "a", "Value": "1"}]))["NAMESPACE"]
    public = operation(sd, sd.create_public_dns_namespace(Name="example.test"))["NAMESPACE"]
    names = [n["Name"] for n in sd.list_namespaces(Filters=[{"Name": "TYPE", "Values": ["HTTP"]}])["Namespaces"]]
    assert names == ["apps"]
    sd.update_http_namespace(Id=http, Namespace={"Description": "h"})
    sd.update_public_dns_namespace(Id=public, Namespace={"Properties": {"DnsProperties": {"SOA": {"TTL": 30}}}})
    assert sd.get_namespace(Id=public)["Namespace"]["Properties"]["DnsProperties"]["SOA"]["TTL"] == 30
    assert error_of(sd.create_service, Name="w", NamespaceId=http,
                    DnsConfig={"DnsRecords": [{"Type": "A", "TTL": 1}]}) == "InvalidInput"
    service = sd.create_service(Name="web", NamespaceId=http)["Service"]
    assert service["Type"] == "HTTP"
    sd.register_instance(ServiceId=service["Id"], InstanceId="a", Attributes={"url": "http://x"})
    assert sd.discover_instances(NamespaceName="apps", ServiceName="web")["Instances"][0]["Attributes"]["url"]
    listed = sd.list_services(Filters=[{"Name": "NAMESPACE_ID", "Values": [http]}])["Services"]
    assert [s["Name"] for s in listed] == ["web"]
    arn = service["Arn"]
    sd.tag_resource(ResourceARN=arn, Tags=[{"Key": "k", "Value": "v"}, {"Key": "x", "Value": "y"}])
    sd.untag_resource(ResourceARN=arn, TagKeys=["x"])
    assert sd.list_tags_for_resource(ResourceARN=arn)["Tags"] == [{"Key": "k", "Value": "v"}]
    assert error_of(sd.discover_instances, NamespaceName="nope", ServiceName="web") == "NamespaceNotFound"
