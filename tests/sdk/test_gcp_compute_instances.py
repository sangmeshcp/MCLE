# verifies(L2): gcp/compute: instances.insert, instances.get, instances.list, instances.delete
# verifies(L2): gcp/compute: instances.start, instances.stop, instances.setMachineType, instances.setDeletionProtection
# verifies(L2): gcp/compute: instances.setLabels, instances.setMetadata, instances.setTags, instances.update
# verifies(L2): gcp/compute: instances.attachDisk, instances.detachDisk
import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import compute_v1

P = "gci"
Z = "us-central1-a"


def _client(cls, url):
    return cls(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=url))


@pytest.fixture
def inst(mcle):
    return _client(compute_v1.InstancesClient, mcle)


@pytest.fixture
def disks(mcle):
    return _client(compute_v1.DisksClient, mcle)


def protect(inst, name, on):
    return inst.set_deletion_protection(request=compute_v1.SetDeletionProtectionInstanceRequest(
        project=P, zone=Z, resource=name, deletion_protection=on))


def make(inst, name, **kw):
    res = compute_v1.Instance(
        name=name,
        machine_type=f"zones/{Z}/machineTypes/e2-medium",
        disks=[compute_v1.AttachedDisk(
            boot=True, auto_delete=True,
            initialize_params=compute_v1.AttachedDiskInitializeParams(
                source_image="projects/debian-cloud/global/images/family/debian-12", disk_size_gb=12))],
        network_interfaces=[compute_v1.NetworkInterface(network="global/networks/default")],
        **kw)
    inst.insert(project=P, zone=Z, instance_resource=res).result()
    return inst.get(project=P, zone=Z, instance=name)


def test_instance_lifecycle(inst, disks):
    i = make(inst, "vm1", labels={"a": "1"})
    assert i.status == "RUNNING" and i.name == "vm1" and i.machine_type.endswith("/machineTypes/e2-medium")
    assert i.self_link.endswith(f"/zones/{Z}/instances/vm1") and i.zone.endswith(f"/zones/{Z}")
    assert i.network_interfaces[0].network.endswith("/global/networks/default")
    assert i.network_interfaces[0].network_i_p
    assert i.disks[0].boot and i.disks[0].source.endswith(f"/zones/{Z}/disks/vm1")
    assert disks.get(project=P, zone=Z, disk="vm1").size_gb == 12

    with pytest.raises(ex.Conflict):
        inst.insert(project=P, zone=Z, instance_resource=compute_v1.Instance(name="vm1")).result()
    with pytest.raises(ex.NotFound):
        inst.get(project=P, zone=Z, instance="missing")
    with pytest.raises(ex.NotFound):
        inst.delete(project=P, zone=Z, instance="missing")

    make(inst, "vm2")
    assert sorted(x.name for x in inst.list(project=P, zone=Z)) == ["vm1", "vm2"]
    assert list(inst.list(project=P, zone="europe-west1-b")) == []

    inst.delete(project=P, zone=Z, instance="vm2").result()
    with pytest.raises(ex.NotFound):
        inst.get(project=P, zone=Z, instance="vm2")
    with pytest.raises(ex.NotFound):
        disks.get(project=P, zone=Z, disk="vm2")
    assert [x.name for x in inst.list(project=P, zone=Z)] == ["vm1"]


def test_start_stop_machine_type_protection(inst):
    make(inst, "st")
    inst.stop(project=P, zone=Z, instance="st").result()
    assert inst.get(project=P, zone=Z, instance="st").status == "TERMINATED"
    inst.set_machine_type(project=P, zone=Z, instance="st",
                          instances_set_machine_type_request_resource=compute_v1.InstancesSetMachineTypeRequest(
                              machine_type=f"zones/{Z}/machineTypes/e2-standard-4")).result()
    assert inst.get(project=P, zone=Z, instance="st").machine_type.endswith("/machineTypes/e2-standard-4")
    inst.start(project=P, zone=Z, instance="st").result()
    assert inst.get(project=P, zone=Z, instance="st").status == "RUNNING"
    with pytest.raises(ex.BadRequest):
        inst.set_machine_type(project=P, zone=Z, instance="st",
                              instances_set_machine_type_request_resource=compute_v1.InstancesSetMachineTypeRequest(
                                  machine_type=f"zones/{Z}/machineTypes/e2-medium"))
    assert inst.get(project=P, zone=Z, instance="st").machine_type.endswith("/machineTypes/e2-standard-4")
    for fn in (inst.start, inst.stop):
        with pytest.raises(ex.NotFound):
            fn(project=P, zone=Z, instance="missing")

    protect(inst, "st", True).result()
    assert inst.get(project=P, zone=Z, instance="st").deletion_protection
    with pytest.raises(ex.BadRequest):
        inst.delete(project=P, zone=Z, instance="st")
    inst.get(project=P, zone=Z, instance="st")
    protect(inst, "st", False).result()
    assert not inst.get(project=P, zone=Z, instance="st").deletion_protection
    inst.delete(project=P, zone=Z, instance="st").result()
    with pytest.raises(ex.NotFound):
        protect(inst, "st", True)


def test_labels_metadata_tags(inst):
    i = make(inst, "meta", labels={"a": "1"})
    fp = i.label_fingerprint
    inst.set_labels(project=P, zone=Z, instance="meta",
                    instances_set_labels_request_resource=compute_v1.InstancesSetLabelsRequest(
                        labels={"b": "2"}, label_fingerprint=fp)).result()
    i = inst.get(project=P, zone=Z, instance="meta")
    assert dict(i.labels) == {"b": "2"} and i.label_fingerprint != fp
    with pytest.raises(ex.PreconditionFailed):
        inst.set_labels(project=P, zone=Z, instance="meta",
                        instances_set_labels_request_resource=compute_v1.InstancesSetLabelsRequest(
                            labels={"c": "3"}, label_fingerprint=fp))
    assert dict(inst.get(project=P, zone=Z, instance="meta").labels) == {"b": "2"}

    mfp = i.metadata.fingerprint
    inst.set_metadata(project=P, zone=Z, instance="meta", metadata_resource=compute_v1.Metadata(
        fingerprint=mfp, items=[compute_v1.Items(key="startup-script", value="echo hi")])).result()
    i = inst.get(project=P, zone=Z, instance="meta")
    assert [(x.key, x.value) for x in i.metadata.items] == [("startup-script", "echo hi")]
    assert i.metadata.fingerprint != mfp
    with pytest.raises(ex.PreconditionFailed):
        inst.set_metadata(project=P, zone=Z, instance="meta", metadata_resource=compute_v1.Metadata(
            fingerprint=mfp, items=[compute_v1.Items(key="k", value="v")]))

    tfp = i.tags.fingerprint
    inst.set_tags(project=P, zone=Z, instance="meta", tags_resource=compute_v1.Tags(
        fingerprint=tfp, items=["web", "ssh"])).result()
    i = inst.get(project=P, zone=Z, instance="meta")
    assert list(i.tags.items) == ["web", "ssh"] and i.tags.fingerprint != tfp
    with pytest.raises(ex.PreconditionFailed):
        inst.set_tags(project=P, zone=Z, instance="meta", tags_resource=compute_v1.Tags(
            fingerprint=tfp, items=["x"]))
    for fn, kw in (
        (inst.set_labels, {"instances_set_labels_request_resource": compute_v1.InstancesSetLabelsRequest(labels={})}),
        (inst.set_metadata, {"metadata_resource": compute_v1.Metadata()}),
        (inst.set_tags, {"tags_resource": compute_v1.Tags()}),
    ):
        with pytest.raises(ex.NotFound):
            fn(project=P, zone=Z, instance="missing", **kw)


def test_attach_detach_and_update(inst, disks):
    make(inst, "att")
    disks.insert(project=P, zone=Z, disk_resource=compute_v1.Disk(name="extra", size_gb=10)).result()
    inst.attach_disk(project=P, zone=Z, instance="att", attached_disk_resource=compute_v1.AttachedDisk(
        source=f"zones/{Z}/disks/extra", device_name="data")).result()
    i = inst.get(project=P, zone=Z, instance="att")
    assert [d.device_name for d in i.disks][-1] == "data" and len(i.disks) == 2
    assert i.disks[1].source.endswith(f"/disks/extra") and not i.disks[1].boot
    with pytest.raises(ex.BadRequest):
        inst.attach_disk(project=P, zone=Z, instance="att", attached_disk_resource=compute_v1.AttachedDisk(
            source=f"zones/{Z}/disks/extra", device_name="data2"))
    with pytest.raises(ex.NotFound):
        inst.attach_disk(project=P, zone=Z, instance="att", attached_disk_resource=compute_v1.AttachedDisk(
            source=f"zones/{Z}/disks/ghost", device_name="g"))
    with pytest.raises(ex.NotFound):
        inst.attach_disk(project=P, zone=Z, instance="missing", attached_disk_resource=compute_v1.AttachedDisk(
            source=f"zones/{Z}/disks/extra"))

    with pytest.raises(ex.BadRequest):
        inst.detach_disk(project=P, zone=Z, instance="att", device_name="nope")
    inst.detach_disk(project=P, zone=Z, instance="att", device_name="data").result()
    assert len(inst.get(project=P, zone=Z, instance="att").disks) == 1
    assert disks.get(project=P, zone=Z, disk="extra").name == "extra"

    cur = inst.get(project=P, zone=Z, instance="att")
    cur.scheduling.preemptible = False
    cur.scheduling.automatic_restart = False
    cur.scheduling.on_host_maintenance = "TERMINATE"
    cur.description = "updated"
    inst.update(project=P, zone=Z, instance="att", instance_resource=cur).result()
    after = inst.get(project=P, zone=Z, instance="att")
    assert after.description == "updated" and after.scheduling.on_host_maintenance == "TERMINATE"
    assert not after.scheduling.automatic_restart and after.name == "att" and after.status == "RUNNING"
    with pytest.raises(ex.NotFound):
        inst.update(project=P, zone=Z, instance="missing", instance_resource=cur)


def test_instance_invalid_disk_name_leaves_no_orphan(inst, disks):
    img = "projects/debian-cloud/global/images/family/debian-12"

    def disk(name):
        return compute_v1.AttachedDisk(initialize_params=compute_v1.AttachedDiskInitializeParams(
            source_image=img, disk_name=name))

    res = compute_v1.Instance(
        name="orphan-vm", machine_type=f"zones/{Z}/machineTypes/e2-medium",
        disks=[disk("boot-ok"), disk("Bad_Name")],
        network_interfaces=[compute_v1.NetworkInterface(network="global/networks/default")])
    with pytest.raises(ex.BadRequest):
        inst.insert(project=P, zone=Z, instance_resource=res).result()
    assert "boot-ok" not in [d.name for d in disks.list(project=P, zone=Z)]

    long = "a" * 61 + "-1"
    res = compute_v1.Instance(
        name=long, machine_type=f"zones/{Z}/machineTypes/e2-medium",
        disks=[disk(None), disk(None)],
        network_interfaces=[compute_v1.NetworkInterface(network="global/networks/default")])
    inst.insert(project=P, zone=Z, instance_resource=res).result()
    assert len({d.source for d in inst.get(project=P, zone=Z, instance=long).disks}) == 2
