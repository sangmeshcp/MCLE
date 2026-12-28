# verifies(L2): oci/containerinstances: CreateContainerInstance, ListContainerInstances, GetContainerInstance, UpdateContainerInstance, DeleteContainerInstance
# verifies(L2): oci/containerinstances: ListWorkRequests, UpdateContainer, ChangeContainerInstanceCompartment
# verifies(L2): oci/containerinstances: StartContainerInstance, StopContainerInstance, RestartContainerInstance, ListContainers, GetContainer, RetrieveLogs, GetWorkRequest
"""OCI Container Instances over the stand-in container CLI."""
import oci
import pytest
import requests

from compute_fake import emulator, linux, until
from test_oci_iam import TENANCY
from test_oci_iam_compartments import Tenant, enforce

pytestmark = linux


@pytest.fixture
def mcle(tmp_path):
    yield from emulator(tmp_path)


def client(t, signed=None):
    return oci.container_instances.ContainerInstanceClient(
        t.cfg, signer=signed or t.admin, service_endpoint=t.url, retry_strategy=oci.retry.NoneRetryStrategy())


def details(compartment, image="iad.ocir.io/ns/tool:1", policy="ALWAYS", container=None, **kw):
    m = oci.container_instances.models
    return m.CreateContainerInstanceDetails(
        compartment_id=compartment, availability_domain="AD-1", shape="CI.Standard.E4.Flex",
        shape_config=m.CreateContainerInstanceShapeConfigDetails(ocpus=1, memory_in_gbs=1),
        vnics=[m.CreateContainerVnicDetails(subnet_id="ocid1.subnet.oc1..x")],
        container_restart_policy=policy,
        containers=[m.CreateContainerDetails(display_name="main", image_url=image, **(container or {}))], **kw)


def state(c, ci, want):
    return until(lambda: (v := c.get_container_instance(ci).data).lifecycle_state == want and v,
                 f"the instance to be {want}")


def test_instances_run_stop_start_and_keep_logs(mcle, tmp_path):
    t = Tenant(mcle.url, tmp_path)
    c = client(t)
    made = c.create_container_instance(details(TENANCY, container={
        "command": ["run"], "arguments": ["--fast"], "environment_variables": {"SECRET": "hush hush"}}))
    ci = made.data.id
    assert c.get_work_request(made.headers["opc-work-request-id"]).data.status == "SUCCEEDED"
    got = state(c, ci, "ACTIVE")
    cid = got.containers[0].container_id
    assert c.get_container(cid).data.image_url == "iad.ocir.io/ns/tool:1"
    assert [x.id for x in c.list_containers(TENANCY).data.items] == [cid]
    assert [x.id for x in c.list_container_instances(TENANCY).data.items] == [ci]
    log = until(lambda: (b := c.retrieve_logs(cid).data.content.decode()).count("args ") and b, "the log")
    assert '"SECRET": "hush hush"' in log and '["--fast"]' in log
    assert "hush" not in "\n".join(mcle.commands())
    [run] = mcle.commands("run ")
    assert "--security-opt=no-new-privileges" in run and "--memory=1024m" in run and "--entrypoint=run" in run

    c.update_container_instance(ci, oci.container_instances.models.UpdateContainerInstanceDetails(display_name="renamed"))
    assert c.get_container_instance(ci).data.display_name == "renamed"
    m = oci.container_instances.models
    c.update_container(cid, m.UpdateContainerDetails(display_name="side"))
    assert c.get_container(cid).data.display_name == "side"
    assert c.list_work_requests(TENANCY).data.items
    moved = "ocid1.compartment.oc1..moved"
    c.change_container_instance_compartment(ci, m.ChangeContainerInstanceCompartmentDetails(compartment_id=moved))
    assert c.get_container_instance(ci).data.compartment_id == moved
    assert [x.id for x in c.list_containers(moved).data.items] == [cid]
    c.change_container_instance_compartment(ci, m.ChangeContainerInstanceCompartmentDetails(compartment_id=TENANCY))
    c.stop_container_instance(ci)
    state(c, ci, "INACTIVE")
    c.start_container_instance(ci)
    state(c, ci, "ACTIVE")
    c.restart_container_instance(ci)
    until(lambda: len(mcle.commands("run ")) == 3, "the restart")
    mcle.post("/_mcle/state/import", mcle.state())
    until(lambda: len(mcle.commands("run ")) == 4, "the instance to run again after an import")
    c.delete_container_instance(ci)
    with pytest.raises(oci.exceptions.ServiceError) as e:
        c.get_container_instance(ci)
    assert e.value.status == 404
    until(lambda: len({i for ids in mcle.removed() for i in ids}) == 4, "every container removed")


def test_an_instance_that_runs_once_ends(mcle, tmp_path):
    c = client(Tenant(mcle.url, tmp_path))
    ok = c.create_container_instance(details(TENANCY, "tool:exit-0", "NEVER")).data.id
    bad = c.create_container_instance(details(TENANCY, "tool:exit-4", "NEVER")).data
    state(c, ok, "INACTIVE")
    state(c, bad.id, "FAILED")
    assert c.get_container(bad.containers[0].container_id).data.exit_code == 4


@pytest.mark.parametrize("change", [
    {"container": {"volume_mounts": [oci.container_instances.models.CreateVolumeMountDetails(mount_path="/h", volume_name="v")]}},
    {"container": {"security_context": oci.container_instances.models.CreateLinuxSecurityContextDetails(run_as_user=0)}},
    {"volumes": [oci.container_instances.models.CreateContainerEmptyDirVolumeDetails(name="v")]},
])
def test_what_reaches_past_the_container_is_refused(mcle, tmp_path, change):
    c = client(Tenant(mcle.url, tmp_path))
    with pytest.raises(oci.exceptions.ServiceError) as e:
        c.create_container_instance(details(TENANCY, **change))
    assert e.value.status == 400 and "MCLE does not run" in e.value.message
    assert c.list_container_instances(TENANCY).data.items == []
    assert mcle.commands("run ") == []


def test_without_sidecars_creating_names_the_flag(tmp_path):
    from conftest import start
    server = start()
    try:
        c = client(Tenant(next(server), tmp_path))
        with pytest.raises(oci.exceptions.ServiceError) as e:
            c.create_container_instance(details(TENANCY))
        assert e.value.status == 501 and "--sidecars" in e.value.message
    finally:
        next(server, None)


def test_a_grant_on_one_compartment_and_a_deny(tmp_path):
    for mcle in emulator(tmp_path):
        t = Tenant(mcle.url, tmp_path)
        app, other = t.compartment(TENANCY, "app"), t.compartment(TENANCY, "other")
        theirs = client(t).create_container_instance(details(other)).data.id
        mine = client(t).create_container_instance(details(app)).data.id
        who = t.principal("devs", "Allow group {group} to manage compute-container-family in compartment app")[1]
        blocked = t.principal("held", "Allow group {group} to manage compute-container-family in compartment app",
                              "Deny group {group} to {{ COMPUTE_CONTAINER_INSTANCE_DELETE }} in compartment app")[1]
        enforce(mcle.url)

        def status(call):
            try:
                call()
            except oci.exceptions.ServiceError as e:
                return e.status
            return 200

        c, held = client(t, who), client(t, blocked)
        assert status(lambda: c.get_container_instance(mine)) == 200
        assert status(lambda: c.get_container_instance(theirs)) == 404
        assert status(lambda: c.create_container_instance(details(app))) == 200
        assert status(lambda: c.create_container_instance(details(other))) == 404
        assert status(lambda: c.stop_container_instance(theirs)) == 404
        assert status(lambda: held.get_container_instance(mine)) == 200
        assert status(lambda: held.delete_container_instance(mine)) == 404
        assert status(lambda: c.delete_container_instance(mine)) == 200
        enforce(mcle.url, "audit")
