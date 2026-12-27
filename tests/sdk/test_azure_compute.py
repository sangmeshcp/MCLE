# verifies(L2): azure/compute: VirtualMachines_CreateOrUpdate, VirtualMachines_Get, VirtualMachines_Update, VirtualMachines_List, VirtualMachines_ListAll, VirtualMachines_ListByLocation, VirtualMachines_Delete
# verifies(L2): azure/compute: VirtualMachines_InstanceView, VirtualMachines_Start, VirtualMachines_PowerOff, VirtualMachines_Deallocate, VirtualMachines_Restart, VirtualMachines_Reapply, VirtualMachines_Redeploy
# verifies(L2): azure/compute: VirtualMachines_ListAvailableSizes, VirtualMachines_AttachDetachDataDisks
# verifies(L2): azure/compute: VirtualMachineExtensions_CreateOrUpdate, VirtualMachineExtensions_Get, VirtualMachineExtensions_Update, VirtualMachineExtensions_List, VirtualMachineExtensions_Delete
# verifies(L2): azure/compute: Disks_CreateOrUpdate, Disks_Get, Disks_Update, Disks_List, Disks_ListByResourceGroup, Disks_Delete
"""Virtual machines and managed disks through the Compute SDK: power states, disks and their
owners, references to other resources, delete options and access checks."""
import uuid

import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.mgmt.compute import ComputeManagementClient
from azure.mgmt.network import NetworkManagementClient
from azure.mgmt.resource.resources import ResourceManagementClient

from azure_iam import Enforced, holder, https  # noqa: F401
from test_azure_arm_resources import SUB, _Bearer, _UnusedCredential

PROVIDERS = f"/subscriptions/{SUB}/resourceGroups/{{}}/providers"


@pytest.fixture
def clients(mcle):
    def make(cls):
        return cls(_UnusedCredential(), SUB, base_url=mcle, authentication_policy=_Bearer())

    group = f"rg-vm-{uuid.uuid4().hex[:8]}"
    make(ResourceManagementClient).resource_groups.create_or_update(group, {"location": "eastus"})
    return group, make(ComputeManagementClient), make(NetworkManagementClient)


# Request bodies are in the wire format, which every SDK release sends as written.
def nic(network, group, name, location="eastus"):
    return network.network_interfaces.begin_create_or_update(group, name, {
        "location": location, "properties": {"ipConfigurations": [{"name": "internal"}]}}).result()


def machine(nics, **storage):
    return {"location": "eastus", "properties": {
        "hardwareProfile": {"vmSize": "Standard_D2s_v5"},
        "osProfile": {"computerName": "box", "adminUsername": "u", "adminPassword": "P@ssw0rd-1234",
                      "linuxConfiguration": {"disablePasswordAuthentication": False}},
        "storageProfile": {"osDisk": {"createOption": "FromImage"}, **storage},
        "networkProfile": {"networkInterfaces": [{"id": n.id} for n in nics]}}}


def interfaces(*nics):
    return {"properties": {"networkProfile": {"networkInterfaces": [{"id": n.id} for n in nics]}}}


def disk_body(size=None, option="Empty", source=None, **extra):
    properties = {"creationData": {"createOption": option}}
    if source:
        properties["creationData"]["sourceResourceId"] = source
    if size:
        properties["diskSizeGB"] = size
    return {"location": "eastus", "properties": properties, **extra}


def resize(gb):
    return {"properties": {"diskSizeGB": gb}}


def refused(call, code):
    with pytest.raises(HttpResponseError) as e:
        call()
    assert e.value.error.code == code, e.value.error
    return e.value


def empty_disk(compute, group, name, size=8, **extra):
    return compute.disks.begin_create_or_update(group, name, disk_body(size, **extra)).result()


def power(compute, group, name):
    view = compute.virtual_machines.instance_view(group, name)
    return next(s.code.split("/")[1] for s in view.statuses if s.code.startswith("PowerState/"))


def test_power_states(clients):
    group, compute, network = clients
    vms = compute.virtual_machines
    interface = nic(network, group, "nic")
    made = vms.begin_create_or_update(group, "box", machine([interface])).result()
    assert made.provisioning_state == "Succeeded" and made.os_profile.admin_password is None
    os_disk = made.storage_profile.os_disk.name
    assert network.network_interfaces.get(group, "nic").virtual_machine.id == made.id
    for action, state, disk in [("begin_power_off", "stopped", "Attached"), ("begin_start", "running", "Attached"),
                                ("begin_deallocate", "deallocated", "Reserved"),
                                ("begin_power_off", "deallocated", "Reserved"),
                                ("begin_start", "running", "Attached"), ("begin_restart", "running", "Attached"),
                                ("begin_reapply", "running", "Attached"), ("begin_redeploy", "running", "Attached")]:
        getattr(vms, action)(group, "box").result()
        assert power(compute, group, "box") == state, action
        assert compute.disks.get(group, os_disk).disk_state == disk, action
    view = vms.get(group, "box", expand="instanceView").instance_view
    assert view.computer_name == "box" and [d.name for d in view.disks] == [os_disk]
    refused(lambda: vms.begin_deallocate(group, "box", hibernate=True).result(), "OperationNotAllowed")
    with pytest.raises(ResourceNotFoundError):
        vms.begin_start(group, "nope").result()
    assert vms.get(group, "BOX").vm_id == made.vm_id
    assert [v.name for v in vms.list(group)] == ["box"]
    assert "box" in [v.name for v in vms.list_all()]
    assert "box" in [v.name for v in vms.list_by_location("eastus")]
    assert "box" not in [v.name for v in vms.list_by_location("westus")]
    sizes = {s.name: s for s in vms.list_available_sizes(group, "box")}
    assert sizes["Standard_D2s_v5"].number_of_cores == 2
    assert vms.begin_update(group, "box", {"tags": {"env": "dev"}}).result().tags == {"env": "dev"}
    assert vms.begin_update(group, "box", {"properties": {"hardwareProfile": {"vmSize": "Standard_D4s_v5"}}}).result() \
        .hardware_profile.vm_size == "Standard_D4s_v5"
    refused(lambda: vms.begin_update(group, "box", {"properties": {"hardwareProfile": {"vmSize": "huge"}}}).result(),
            "InvalidParameter")
    refused(lambda: vms.begin_update(group, "box", {"properties": {"osProfile": {"computerName": "other"}}}).result(),
            "PropertyChangeNotAllowed")


def test_extensions(clients):
    group, compute, network = clients
    ext = compute.virtual_machine_extensions
    body = {"location": "eastus", "properties": {
        "publisher": "Microsoft.Azure.Extensions", "type": "CustomScript", "typeHandlerVersion": "2.1"}}
    refused(lambda: ext.begin_create_or_update(group, "box", "script", body).result(), "ParentResourceNotFound")
    compute.virtual_machines.begin_create_or_update(group, "box", machine([nic(network, group, "nic")])).result()
    assert ext.begin_create_or_update(group, "box", "script", body).result().provisioning_state == "Succeeded"
    assert ext.begin_update(group, "box", "script", {"properties": {"autoUpgradeMinorVersion": True}}).result() \
        .auto_upgrade_minor_version
    assert ext.get(group, "box", "script").type_handler_version == "2.1"
    listed = ext.list(group, "box")
    assert [e.name for e in listed.value] == ["script"]
    view = compute.virtual_machines.instance_view(group, "box")
    assert [e.type for e in view.extensions] == ["Microsoft.Azure.Extensions.CustomScript"]
    compute.virtual_machines.begin_deallocate(group, "box").result()
    refused(lambda: ext.begin_delete(group, "box", "script").result(), "OperationNotAllowed")
    compute.virtual_machines.begin_start(group, "box").result()
    ext.begin_delete(group, "box", "script").result()
    with pytest.raises(ResourceNotFoundError):
        ext.get(group, "box", "script")


def test_disks(clients):
    group, compute, _ = clients
    disks = compute.disks
    made = empty_disk(compute, group, "data", sku={"name": "Premium_LRS"})
    assert made.disk_state == "Unattached" and made.disk_size_bytes == 8 << 30
    assert disks.begin_update(group, "data", resize(16)).result().disk_size_gb == 16
    refused(lambda: disks.begin_update(group, "data", resize(8)).result(), "OperationNotAllowed")
    assert disks.begin_update(group, "data", {"sku": {"name": "Standard_LRS"}}).result().sku.name == "Standard_LRS"
    again = empty_disk(compute, group, "data", 32)
    assert again.disk_size_gb == 32 and again.unique_id == made.unique_id
    refused(lambda: empty_disk(compute, group, "bad", sku={"name": "Tape_LRS"}), "InvalidParameter")
    refused(lambda: disks.begin_create_or_update(group, "bad", disk_body()).result(), "InvalidParameter")
    refused(lambda: disks.begin_create_or_update(group, "bad", disk_body(
        option="Copy", source=made.id + "-gone")).result(), "InvalidResourceReference")
    copy = disks.begin_create_or_update(group, "copy", disk_body(option="Copy", source=made.id)).result()
    assert copy.creation_data.source_resource_id == made.id
    assert sorted(d.name for d in disks.list_by_resource_group(group)) == ["copy", "data"]
    assert {"copy", "data"} <= {d.name for d in disks.list()}
    disks.begin_delete(group, "copy").result()
    with pytest.raises(ResourceNotFoundError):
        disks.get(group, "copy")


def test_attach_detach_and_delete_options(clients):
    group, compute, network = clients
    vms, disks = compute.virtual_machines, compute.disks
    first, second = nic(network, group, "nic-a"), nic(network, group, "nic-b")
    data = empty_disk(compute, group, "data")
    body = machine([first], dataDisks=[
        {"lun": 0, "createOption": "Attach", "managedDisk": {"id": data.id}},
        {"lun": 1, "createOption": "Empty", "diskSizeGB": 4, "name": "scratch", "deleteOption": "Delete"}])
    made = vms.begin_create_or_update(group, "box", body).result()
    assert [d.name for d in made.storage_profile.data_disks] == ["data", "scratch"]
    assert disks.get(group, "data").managed_by == made.id
    assert disks.get(group, "scratch").disk_state == "Attached"
    os_disk = made.storage_profile.os_disk.name

    refused(lambda: disks.begin_delete(group, "data").result(), "OperationNotAllowed")
    refused(lambda: vms.begin_create_or_update(group, "thief", machine([second], dataDisks=[
        {"lun": 0, "createOption": "Attach", "managedDisk": {"id": data.id}}])).result(), "ConflictingUserInput")
    refused(lambda: vms.begin_create_or_update(group, "thief", machine([first])).result(), "NicInUse")
    refused(lambda: network.network_interfaces.begin_delete(group, "nic-a").result(), "NicInUse")
    # A data disk grows while the machine runs; the OS disk only when it is deallocated.
    assert disks.begin_update(group, "data", resize(64)).result().disk_state == "Attached"
    refused(lambda: disks.begin_update(group, os_disk, resize(64)).result(), "OperationNotAllowed")
    refused(lambda: disks.begin_update(group, "data", {"sku": {"name": "Premium_LRS"}}).result(),
            "OperationNotAllowed")
    refused(lambda: vms.begin_update(group, "box", interfaces(first, second)).result(),
        "AddingOrRemovingNetworkInterfacesOnARunningVirtualMachineNotSupported")

    profile = vms.begin_attach_detach_data_disks(group, "box", {
        "dataDisksToDetach": [{"diskId": data.id}]}).result()
    assert [d.name for d in profile.data_disks] == ["scratch"]
    freed = disks.get(group, "data")
    assert freed.disk_state == "Unattached" and freed.managed_by is None
    profile = vms.begin_attach_detach_data_disks(group, "box", {
        "dataDisksToAttach": [{"diskId": data.id, "lun": 3}]}).result()
    assert sorted(d.lun for d in profile.data_disks) == [1, 3]
    refused(lambda: vms.begin_attach_detach_data_disks(group, "box", {
        "dataDisksToAttach": [{"diskId": data.id + "-gone"}]}).result(), "InvalidResourceReference")

    vms.begin_deallocate(group, "box").result()
    assert disks.begin_update(group, os_disk, resize(64)).result().disk_state == "Reserved"
    vms.begin_update(group, "box", interfaces(second)).result()
    assert network.network_interfaces.get(group, "nic-a").virtual_machine is None
    network.network_interfaces.begin_delete(group, "nic-a").result()

    vms.begin_delete(group, "box").result()
    with pytest.raises(ResourceNotFoundError):
        disks.get(group, "scratch")
    assert disks.get(group, "data").disk_state == "Unattached"
    assert disks.get(group, os_disk).managed_by is None
    assert network.network_interfaces.get(group, "nic-b").virtual_machine is None


def test_references(clients):
    group, compute, network = clients
    vms = compute.virtual_machines
    ghost = nic(network, group, "nic")
    missing = machine([ghost])
    missing["properties"]["networkProfile"]["networkInterfaces"][0]["id"] += "-gone"
    refused(lambda: vms.begin_create_or_update(group, "box", missing).result(), "InvalidResourceReference")
    refused(lambda: vms.begin_create_or_update(group, "box", machine(
        [nic(network, group, "far", "westus")])).result(), "InvalidResourceReference")
    image = f"{PROVIDERS.format(group)}/Microsoft.Compute/images/gone"
    refused(lambda: vms.begin_create_or_update(
        group, "box", machine([ghost], imageReference={"id": image})).result(), "InvalidParameter")
    attach = machine([ghost])
    attach["properties"]["storageProfile"]["osDisk"] = {
        "createOption": "Attach", "managedDisk": {"id": f"{PROVIDERS.format(group)}/Microsoft.Compute/disks/gone"}}
    refused(lambda: vms.begin_create_or_update(group, "box", attach).result(), "InvalidResourceReference")
    assert list(vms.list(group)) == [] and list(compute.disks.list_by_resource_group(group)) == []


def test_access(https, monkeypatch):
    admin = holder(https, monkeypatch, "Contributor", ComputeManagementClient)
    network = holder(https, monkeypatch, "Contributor", NetworkManagementClient)
    reader = holder(https, monkeypatch, "Reader", ComputeManagementClient)
    group = "scoped"
    vms = admin.virtual_machines
    with Enforced(https[0]):
        name = f"vm-{uuid.uuid4().hex[:6]}"
        vms.begin_create_or_update(group, name, machine([nic(network, group, f"nic-{name}")])).result()
        vms.begin_deallocate(group, name).result()
        assert reader.virtual_machines.get(group, name).name == name
        assert reader.virtual_machines.instance_view(group, name).statuses
        for call in [lambda: reader.virtual_machines.begin_start(group, name),
                     lambda: reader.virtual_machines.begin_delete(group, name),
                     lambda: reader.virtual_machines.begin_attach_detach_data_disks(group, name, {}),
                     lambda: reader.disks.begin_create_or_update(group, "d", disk_body(1))]:
            refused(lambda: call().result(), "AuthorizationFailed")
        vms.begin_delete(group, name).result()


def test_links_survive_updates_and_end_with_the_machine(clients):
    group, compute, network = clients
    address = {"location": "eastus", "properties": {"publicIPAllocationMethod": "Static"}}
    ip = network.public_ip_addresses.begin_create_or_update(group, "ip", address).result()
    body = {"location": "eastus", "properties": {"ipConfigurations": [
        {"name": "internal", "properties": {"publicIPAddress": {"id": ip.id}}}]}}
    card = network.network_interfaces.begin_create_or_update(group, "card", body).result()
    vm = machine([card])
    vm["properties"]["networkProfile"]["networkInterfaces"][0]["properties"] = {"deleteOption": "Delete"}
    compute.virtual_machines.begin_create_or_update(group, "vm", vm).result()

    # Writing them again, as an update of their tags does, keeps what they are attached to.
    network.network_interfaces.begin_create_or_update(group, "card", {**body, "tags": {"a": "b"}}).result()
    network.public_ip_addresses.begin_create_or_update(group, "ip", {**address, "tags": {"a": "b"}}).result()
    refused(lambda: network.network_interfaces.begin_delete(group, "card").result(), "NicInUse")
    refused(lambda: network.public_ip_addresses.begin_delete(group, "ip").result(), "PublicIPAddressCannotBeDeleted")

    compute.virtual_machines.begin_delete(group, "vm").result()
    with pytest.raises(ResourceNotFoundError):
        network.network_interfaces.get(group, "card")
    network.public_ip_addresses.begin_delete(group, "ip").result()
