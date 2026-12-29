# verifies(L2): oci/identity: CreateTagDefault, GetTagDefault, ListTagDefaults, UpdateTagDefault, DeleteTagDefault
# verifies(L2): oci/identity: CreateNetworkSource, GetNetworkSource, ListNetworkSources, UpdateNetworkSource, DeleteNetworkSource
# verifies(L2): oci/identity: MoveCompartment, ChangeTagNamespaceCompartment
import oci
import pytest

from test_oci_iam_compartments import Tenant, enforce


def status(fn, *a, **kw):
    with pytest.raises(oci.exceptions.ServiceError) as e:
        fn(*a, **kw)
    return e.value.status


def test_tag_defaults_network_sources_and_moves(mcle, tmp_path):
    t = Tenant(mcle, tmp_path)
    iam = oci.identity.IdentityClient(t.cfg, signer=t.admin, service_endpoint=mcle)
    M = oci.identity.models
    tenancy = t.cfg["tenancy"]

    def compartment(name, parent=tenancy):
        return iam.create_compartment(M.CreateCompartmentDetails(compartment_id=parent, name=name, description=name)).data.id

    a, b = compartment("mv-a"), compartment("mv-b")
    child = compartment("mv-child", a)
    iam.move_compartment(child, M.MoveCompartmentDetails(target_compartment_id=b))
    assert iam.get_compartment(child).data.compartment_id == b
    assert status(iam.move_compartment, b, M.MoveCompartmentDetails(target_compartment_id=child)) == 400

    ns = iam.create_tag_namespace(M.CreateTagNamespaceDetails(compartment_id=tenancy, name="ns", description="d")).data
    tag = iam.create_tag(ns.id, M.CreateTagDetails(name="owner", description="d")).data
    default = iam.create_tag_default(M.CreateTagDefaultDetails(compartment_id=a, tag_definition_id=tag.id, value="x")).data
    assert default.tag_definition_name == "owner"
    iam.update_tag_default(default.id, M.UpdateTagDefaultDetails(value="y"))
    assert iam.get_tag_default(default.id).data.value == "y"
    assert [d.id for d in iam.list_tag_defaults(compartment_id=a).data] == [default.id]
    iam.change_tag_namespace_compartment(ns.id, M.ChangeTagNamespaceCompartmentDetail(compartment_id=a))
    assert iam.get_tag_namespace(ns.id).data.compartment_id == a

    src = iam.create_network_source(M.CreateNetworkSourceDetails(
        compartment_id=tenancy, name="office", description="d", public_source_list=["203.0.113.0/24"])).data
    iam.update_network_source(src.id, M.UpdateNetworkSourceDetails(description="e"))
    assert iam.get_network_source(src.id).data.description == "e"
    assert [s.name for s in iam.list_network_sources(tenancy).data] == ["office"]

    viewer = oci.identity.IdentityClient(
        t.cfg, signer=t.principal("netview", "Allow group {group} to inspect compartments in tenancy")[1],
        service_endpoint=mcle)
    enforce(mcle)
    try:
        assert status(viewer.move_compartment, child, M.MoveCompartmentDetails(target_compartment_id=a)) == 404
        assert viewer.list_compartments(tenancy).data
    finally:
        enforce(mcle, "audit")

    iam.delete_tag_default(default.id)
    iam.delete_network_source(src.id)
    assert status(iam.get_network_source, src.id) == 404
