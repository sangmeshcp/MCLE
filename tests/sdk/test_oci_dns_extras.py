# verifies(L2): oci/dns: CreateView, GetView, ListViews, UpdateView, DeleteView, ChangeViewCompartment
# verifies(L2): oci/dns: ListResolvers, GetResolver, UpdateResolver, ChangeResolverCompartment
# verifies(L2): oci/dns: CreateResolverEndpoint, GetResolverEndpoint, ListResolverEndpoints, UpdateResolverEndpoint, DeleteResolverEndpoint
# verifies(L2): oci/dns: CreateSteeringPolicy, GetSteeringPolicy, ListSteeringPolicies, UpdateSteeringPolicy, DeleteSteeringPolicy, ChangeSteeringPolicyCompartment
# verifies(L2): oci/dns: CreateSteeringPolicyAttachment, GetSteeringPolicyAttachment, ListSteeringPolicyAttachments, UpdateSteeringPolicyAttachment, DeleteSteeringPolicyAttachment
# verifies(L2): oci/dns: CreateTsigKey, GetTsigKey, ListTsigKeys, UpdateTsigKey, DeleteTsigKey
# verifies(L2): oci/dns: GetDomainRecords, UpdateDomainRecords, PatchDomainRecords, DeleteDomainRecords, ChangeZoneCompartment
import oci
import pytest

from test_oci_iam_compartments import Tenant, enforce

COMP = "ocid1.compartment.oc1..c"
OTHER = "ocid1.compartment.oc1..d"


def status(fn, *a, **kw):
    with pytest.raises(oci.exceptions.ServiceError) as e:
        fn(*a, **kw)
    return e.value.status


def test_domain_records_views_resolvers_and_steering(mcle, tmp_path):
    t = Tenant(mcle, tmp_path)
    kw = {"signer": t.admin, "service_endpoint": mcle}
    dns = oci.dns.DnsClient(t.cfg, **kw)
    M = oci.dns.models
    zone = dns.create_zone(M.CreateZoneDetails(name="example.test", zone_type="PRIMARY", compartment_id=COMP)).data

    def rec(rtype, rdata, **more):
        return M.RecordDetails(domain="a.example.test", rtype=rtype, rdata=rdata, ttl=60, **more)

    dns.update_domain_records("example.test", "a.example.test", M.UpdateDomainRecordsDetails(
        items=[rec("A", "10.0.0.1"), rec("TXT", "\"x\"")]))
    assert {r.rtype for r in dns.get_domain_records("example.test", "a.example.test").data.items} == {"A", "TXT"}
    dns.patch_domain_records("example.test", "a.example.test", M.PatchDomainRecordsDetails(items=[
        M.RecordOperation(domain="a.example.test", rtype="A", rdata="10.0.0.2", ttl=60, operation="ADD")]))
    assert len(dns.get_domain_records("example.test", "a.example.test").data.items) == 3
    dns.delete_domain_records("example.test", "a.example.test")
    assert dns.get_domain_records("example.test", "a.example.test").data.items == []
    dns.delete_domain_records("example.test", "example.test")
    assert {r.rtype for r in dns.get_domain_records("example.test", "example.test").data.items} == {"SOA", "NS"}

    view = dns.create_view(M.CreateViewDetails(compartment_id=COMP, display_name="v")).data
    dns.update_view(view.id, M.UpdateViewDetails(display_name="v2"))
    assert dns.get_view(view.id).data.display_name == "v2"
    assert [v.id for v in dns.list_views(COMP).data] == [view.id]

    net = oci.core.VirtualNetworkClient(t.cfg, **kw)
    vcn = net.create_vcn(oci.core.models.CreateVcnDetails(compartment_id=COMP, cidr_block="10.0.0.0/16", display_name="n")).data
    [resolver] = [r for r in dns.list_resolvers(COMP).data if r.attached_vcn_id == vcn.id]
    assert dns.get_resolver(resolver.id).data.attached_vcn_id == vcn.id
    dns.update_resolver(resolver.id, M.UpdateResolverDetails(attached_views=[M.AttachedViewDetails(view_id=view.id)]))
    assert dns.get_resolver(resolver.id).data.attached_views[0].view_id == view.id
    dns.create_resolver_endpoint(resolver.id, M.CreateResolverVnicEndpointDetails(
        name="ep", subnet_id="ocid1.subnet.oc1..x", is_listening=True, is_forwarding=False))
    dns.update_resolver_endpoint(resolver.id, "ep", M.UpdateResolverVnicEndpointDetails(nsg_ids=["n"]))
    assert dns.get_resolver_endpoint(resolver.id, "ep").data.is_listening
    assert [e.name for e in dns.list_resolver_endpoints(resolver.id).data] == ["ep"]
    dns.delete_resolver_endpoint(resolver.id, "ep")
    assert status(dns.get_resolver_endpoint, resolver.id, "ep") == 404
    dns.change_resolver_compartment(resolver.id, M.ChangeResolverCompartmentDetails(compartment_id=OTHER))

    policy = dns.create_steering_policy(M.CreateSteeringPolicyDetails(
        compartment_id=COMP, display_name="p", template="CUSTOM")).data
    dns.update_steering_policy(policy.id, M.UpdateSteeringPolicyDetails(ttl=10))
    assert dns.get_steering_policy(policy.id).data.ttl == 10
    assert [p.id for p in dns.list_steering_policies(COMP).data] == [policy.id]
    att = dns.create_steering_policy_attachment(M.CreateSteeringPolicyAttachmentDetails(
        steering_policy_id=policy.id, zone_id=zone.id, domain_name="a.example.test")).data
    dns.update_steering_policy_attachment(att.id, M.UpdateSteeringPolicyAttachmentDetails(display_name="att"))
    assert dns.get_steering_policy_attachment(att.id).data.display_name == "att"
    assert [a.id for a in dns.list_steering_policy_attachments(COMP).data] == [att.id]
    assert status(dns.delete_steering_policy, policy.id) == 409
    dns.delete_steering_policy_attachment(att.id)
    dns.change_steering_policy_compartment(policy.id, M.ChangeSteeringPolicyCompartmentDetails(compartment_id=OTHER))
    dns.delete_steering_policy(policy.id)

    key = dns.create_tsig_key(M.CreateTsigKeyDetails(
        compartment_id=COMP, name="k", algorithm="hmac-sha256", secret="c2VjcmV0")).data
    dns.update_tsig_key(key.id, M.UpdateTsigKeyDetails(freeform_tags={"a": "b"}))
    assert dns.get_tsig_key(key.id).data.freeform_tags == {"a": "b"}
    assert [k.name for k in dns.list_tsig_keys(COMP).data] == ["k"]

    viewer = oci.dns.DnsClient(
        t.cfg, signer=t.principal("dnsview", "Allow group {group} to read dns-views in tenancy")[1],
        service_endpoint=mcle)
    enforce(mcle)
    try:
        assert viewer.get_view(view.id).data.id == view.id
        assert status(viewer.delete_view, view.id) == 404
    finally:
        enforce(mcle, "audit")
    dns.delete_tsig_key(key.id)
    dns.change_view_compartment(view.id, M.ChangeViewCompartmentDetails(compartment_id=OTHER))
    dns.delete_view(view.id)
    dns.change_zone_compartment(zone.id, M.ChangeZoneCompartmentDetails(compartment_id=OTHER))
    assert dns.get_zone(zone.id).data.compartment_id == OTHER
