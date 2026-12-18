# verifies(L2): gcp/compute: instanceTemplates.insert, instanceTemplates.get, instanceTemplates.list, instanceTemplates.delete
# verifies(L2): gcp/compute: instanceGroupManagers.insert, instanceGroupManagers.get, instanceGroupManagers.list, instanceGroupManagers.delete
import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import compute_v1

P = "gct"
Z = "us-central1-a"


def _client(cls, url):
    return cls(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=url))


@pytest.fixture
def tpl(mcle):
    return _client(compute_v1.InstanceTemplatesClient, mcle)


@pytest.fixture
def igm(mcle):
    return _client(compute_v1.InstanceGroupManagersClient, mcle)


def template(name):
    return compute_v1.InstanceTemplate(
        name=name,
        properties=compute_v1.InstanceProperties(
            machine_type="e2-medium",
            disks=[compute_v1.AttachedDisk(
                boot=True, auto_delete=True,
                initialize_params=compute_v1.AttachedDiskInitializeParams(
                    source_image="projects/debian-cloud/global/images/family/debian-12"))],
            network_interfaces=[compute_v1.NetworkInterface(network="global/networks/default")],
            labels={"t": "1"}))


def test_template_lifecycle(tpl):
    tpl.insert(project=P, instance_template_resource=template("t1")).result()
    t = tpl.get(project=P, instance_template="t1")
    assert t.name == "t1" and t.properties.machine_type == "e2-medium" and dict(t.properties.labels) == {"t": "1"}
    assert t.self_link.endswith("/global/instanceTemplates/t1")
    with pytest.raises(ex.Conflict):
        tpl.insert(project=P, instance_template_resource=template("t1")).result()
    with pytest.raises(ex.NotFound):
        tpl.get(project=P, instance_template="missing")
    with pytest.raises(ex.NotFound):
        tpl.delete(project=P, instance_template="missing")
    tpl.insert(project=P, instance_template_resource=template("t2")).result()
    assert sorted(x.name for x in tpl.list(project=P)) == ["t1", "t2"]
    tpl.delete(project=P, instance_template="t2").result()
    with pytest.raises(ex.NotFound):
        tpl.get(project=P, instance_template="t2")
    assert [x.name for x in tpl.list(project=P)] == ["t1"]


def test_instance_group_manager_lifecycle(tpl, igm):
    tpl.insert(project=P, instance_template_resource=template("gt")).result()
    url = f"projects/{P}/global/instanceTemplates/gt"
    igm.insert(project=P, zone=Z, instance_group_manager_resource=compute_v1.InstanceGroupManager(
        name="g1", instance_template=url, base_instance_name="web", target_size=2)).result()
    g = igm.get(project=P, zone=Z, instance_group_manager="g1")
    assert g.name == "g1" and g.target_size == 2 and g.base_instance_name == "web"
    assert g.instance_template.endswith("/global/instanceTemplates/gt")
    assert g.self_link.endswith(f"/zones/{Z}/instanceGroupManagers/g1")
    with pytest.raises(ex.Conflict):
        igm.insert(project=P, zone=Z, instance_group_manager_resource=compute_v1.InstanceGroupManager(
            name="g1", instance_template=url, base_instance_name="web"))
    with pytest.raises(ex.BadRequest):
        igm.insert(project=P, zone=Z, instance_group_manager_resource=compute_v1.InstanceGroupManager(
            name="g2", base_instance_name="web"))
    with pytest.raises(ex.NotFound):
        igm.insert(project=P, zone=Z, instance_group_manager_resource=compute_v1.InstanceGroupManager(
            name="g3", instance_template=f"projects/{P}/global/instanceTemplates/ghost", base_instance_name="web"))
    with pytest.raises(ex.NotFound):
        igm.get(project=P, zone=Z, instance_group_manager="missing")
    with pytest.raises(ex.NotFound):
        igm.delete(project=P, zone=Z, instance_group_manager="missing")

    assert [x.name for x in igm.list(project=P, zone=Z)] == ["g1"]
    assert list(igm.list(project=P, zone="europe-west1-b")) == []

    with pytest.raises(ex.BadRequest):
        tpl.delete(project=P, instance_template="gt")
    igm.delete(project=P, zone=Z, instance_group_manager="g1").result()
    with pytest.raises(ex.NotFound):
        igm.get(project=P, zone=Z, instance_group_manager="g1")
    tpl.delete(project=P, instance_template="gt").result()


def test_instance_group_manager_versions_protect_template(tpl, igm):
    tpl.insert(project=P, instance_template_resource=template("vt")).result()
    url = f"projects/{P}/global/instanceTemplates/vt"
    igm.insert(project=P, zone=Z, instance_group_manager_resource=compute_v1.InstanceGroupManager(
        name="vg", base_instance_name="web",
        versions=[compute_v1.InstanceGroupManagerVersion(instance_template=url)])).result()
    with pytest.raises(ex.BadRequest):
        tpl.delete(project=P, instance_template="vt")
    igm.delete(project=P, zone=Z, instance_group_manager="vg").result()
    tpl.delete(project=P, instance_template="vt").result()
