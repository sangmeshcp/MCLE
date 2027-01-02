# verifies(L2): azure/compute: VirtualMachineScaleSets_CreateOrUpdate, VirtualMachineScaleSets_Get, VirtualMachineScaleSets_Update, VirtualMachineScaleSets_Delete, VirtualMachineScaleSets_List, VirtualMachineScaleSets_ListAll, VirtualMachineScaleSets_ListByLocation
# verifies(L2): azure/compute: VirtualMachineScaleSets_Start, VirtualMachineScaleSets_PowerOff, VirtualMachineScaleSets_Deallocate, VirtualMachineScaleSets_Restart, VirtualMachineScaleSets_Reapply, VirtualMachineScaleSets_Redeploy
# verifies(L2): azure/compute: VirtualMachineScaleSets_DeleteInstances, VirtualMachineScaleSets_UpdateInstances, VirtualMachineScaleSets_GetInstanceView, VirtualMachineScaleSets_ListSkus
# verifies(L2): azure/compute: VirtualMachineScaleSetExtensions_CreateOrUpdate, VirtualMachineScaleSetExtensions_Get, VirtualMachineScaleSetExtensions_Update, VirtualMachineScaleSetExtensions_List, VirtualMachineScaleSetExtensions_Delete
# verifies(L2): azure/compute: VirtualMachineScaleSetVMs_Get, VirtualMachineScaleSetVMs_List, VirtualMachineScaleSetVMs_Delete, VirtualMachineScaleSetVMs_GetInstanceView
# verifies(L2): azure/compute: VirtualMachineScaleSetVMs_Start, VirtualMachineScaleSetVMs_PowerOff, VirtualMachineScaleSetVMs_Deallocate, VirtualMachineScaleSetVMs_Restart, VirtualMachineScaleSetVMs_Redeploy
"""Virtual machine scale sets through the Compute SDK: instances follow the capacity and the
model, and keep their own power state."""
from azure.core.exceptions import ResourceNotFoundError
import pytest

from azure.mgmt.resource.resources import ResourceManagementClient

from test_azure_arm_resources import SUB, _Bearer, _UnusedCredential
from test_azure_compute import PROVIDERS, clients, refused  # noqa: F401


def subnet(network, group):
    network.virtual_networks.begin_create_or_update(group, "net", {
        "location": "eastus", "properties": {
            "addressSpace": {"addressPrefixes": ["10.0.0.0/16"]},
            "subnets": [{"name": "app", "properties": {"addressPrefix": "10.0.0.0/24"}}]}}).result()
    return f"{PROVIDERS.format(group)}/Microsoft.Network/virtualNetworks/net/subnets/app"


def scale_set(subnet_id, capacity=2, mode="Manual", size="Standard_D2s_v5"):
    return {
        "location": "eastus", "sku": {"name": size, "capacity": capacity}, "properties": {
            "upgradePolicy": {"mode": mode},
            "virtualMachineProfile": {
                "osProfile": {"computerNamePrefix": "web", "adminUsername": "u", "adminPassword": "P@ssw0rd-1234"},
                "storageProfile": {"osDisk": {"createOption": "FromImage"}},
                "networkProfile": {"networkInterfaceConfigurations": [{"name": "nic", "properties": {
                    "primary": True, "ipConfigurations": [
                        {"name": "ip", "properties": {"subnet": {"id": subnet_id}}}]}}]}}}}


def ids(compute, group, name="web"):
    return [v.instance_id for v in compute.virtual_machine_scale_set_vms.list(group, name)]


def power(compute, group, instance, name="web"):
    view = compute.virtual_machine_scale_set_vms.get_instance_view(group, name, instance)
    return next(s.code.split("/")[1] for s in view.statuses if s.code.startswith("PowerState/"))


def size_of(body):
    return {"sku": {"name": body}}


def test_model_instances_and_scaling(clients):
    group, compute, network = clients
    sets = compute.virtual_machine_scale_sets
    sid = subnet(network, group)
    made = sets.begin_create_or_update(group, "web", scale_set(sid)).result()
    assert made.provisioning_state == "Succeeded" and made.orchestration_mode == "Uniform"
    assert made.sku.tier == "Standard" and made.unique_id
    assert made.virtual_machine_profile.os_profile.admin_password is None
    assert ids(compute, group) == ["0", "1"]
    first = compute.virtual_machine_scale_set_vms.get(group, "web", "0")
    assert first.name == "web_0" and first.os_profile.computer_name == "web000000"
    assert first.latest_model_applied and first.sku.name == "Standard_D2s_v5"
    assert sets.get(group, "WEB").unique_id == made.unique_id
    assert [s.name for s in sets.list(group)] == ["web"]
    assert "web" in [s.name for s in sets.list_all()]
    assert "web" in [s.name for s in sets.list_by_location("eastus")]
    assert "web" not in [s.name for s in sets.list_by_location("westus")]

    sets.begin_update(group, "web", {"sku": {"capacity": 4}}).result()
    assert ids(compute, group) == ["0", "1", "2", "3"]
    sets.begin_update(group, "web", {"sku": {"capacity": 1}}).result()
    assert ids(compute, group) == ["0"]
    sets.begin_update(group, "web", {"sku": {"capacity": 3}}).result()
    # Instance ids are never reused.
    assert ids(compute, group) == ["0", "4", "5"]
    sets.begin_delete_instances(group, "web", {"instanceIds": ["4"]}).result()
    assert ids(compute, group) == ["0", "5"] and sets.get(group, "web").sku.capacity == 2
    compute.virtual_machine_scale_set_vms.begin_delete(group, "web", "5").result()
    assert ids(compute, group) == ["0"] and sets.get(group, "web").sku.capacity == 1
    summary = sets.get_instance_view(group, "web").virtual_machine.statuses_summary
    assert [(s.code, s.count) for s in summary] == [("ProvisioningState/succeeded", 1)]
    sizes = [s.sku.name for s in sets.list_skus(group, "web")]
    assert "Standard_D4s_v5" in sizes

    sets.begin_delete(group, "web").result()
    sets.begin_delete(group, "web").result()
    with pytest.raises(ResourceNotFoundError):
        sets.get(group, "web")
    with pytest.raises(ResourceNotFoundError):
        compute.virtual_machine_scale_set_vms.get(group, "web", "0")
    again = sets.begin_create_or_update(group, "web", scale_set(sid, capacity=1)).result()
    assert again.unique_id != made.unique_id and ids(compute, group) == ["0"]


def test_upgrade_policy_decides_when_instances_follow_the_model(clients):
    group, compute, network = clients
    sets, vms = compute.virtual_machine_scale_sets, compute.virtual_machine_scale_set_vms
    sid = subnet(network, group)
    for name, mode in [("web", "Manual"), ("auto", "Automatic")]:
        sets.begin_create_or_update(group, name, scale_set(sid, mode=mode)).result()
        sets.begin_update(group, name, size_of("Standard_D4s_v5")).result()
    assert vms.get(group, "auto", "0").sku.name == "Standard_D4s_v5"
    old = vms.get(group, "web", "0")
    assert old.sku.name == "Standard_D2s_v5" and not old.latest_model_applied
    assert list(vms.list(group, "web", filter="properties/latestModelApplied eq true")) == []
    sets.begin_update_instances(group, "web", {"instanceIds": ["0"]}).result()
    assert vms.get(group, "web", "0").sku.name == "Standard_D4s_v5"
    assert vms.get(group, "web", "1").sku.name == "Standard_D2s_v5"
    sets.begin_update_instances(group, "web", {"instanceIds": ["*"]}).result()
    assert all(v.latest_model_applied for v in vms.list(group, "web"))
    refused(lambda: sets.begin_update_instances(group, "web", {"instanceIds": ["9"]}).result(), "InvalidParameter")


def test_power_states(clients):
    group, compute, network = clients
    sets, vms = compute.virtual_machine_scale_sets, compute.virtual_machine_scale_set_vms
    sets.begin_create_or_update(group, "web", scale_set(subnet(network, group))).result()
    sets.begin_deallocate(group, "web", vm_instance_i_ds={"instanceIds": ["0"]}).result()
    assert (power(compute, group, "0"), power(compute, group, "1")) == ("deallocated", "running")
    sets.begin_power_off(group, "web").result()
    assert (power(compute, group, "0"), power(compute, group, "1")) == ("deallocated", "stopped")
    for action in ["begin_start", "begin_restart", "begin_reapply", "begin_redeploy"]:
        getattr(sets, action)(group, "web").result()
        assert (power(compute, group, "0"), power(compute, group, "1")) == ("running", "running"), action
    for action, state in [("begin_power_off", "stopped"), ("begin_start", "running"),
                          ("begin_deallocate", "deallocated"), ("begin_restart", "running"),
                          ("begin_redeploy", "running")]:
        getattr(vms, action)(group, "web", "1").result()
        assert power(compute, group, "1") == state, action
    refused(lambda: sets.begin_deallocate(group, "web", hibernate=True).result(), "OperationNotAllowed")
    seen = vms.get(group, "web", "1", expand="instanceView").instance_view
    assert seen.computer_name == "web000001"
    with pytest.raises(ResourceNotFoundError):
        vms.begin_start(group, "web", "9").result()


def test_extensions_and_refusals(clients):
    group, compute, network = clients
    sets = compute.virtual_machine_scale_sets
    ext = compute.virtual_machine_scale_set_extensions
    sid = subnet(network, group)
    sets.begin_create_or_update(group, "web", scale_set(sid, capacity=1)).result()
    made = ext.begin_create_or_update(group, "web", "init", {"properties": {
        "publisher": "Microsoft.Azure.Extensions", "type": "CustomScript", "typeHandlerVersion": "2.1",
        "settings": {"commandToExecute": "true"}, "protectedSettings": {"key": "secret"}}}).result()
    assert made.name == "init" and made.protected_settings is None
    # A change to the model's extensions leaves a Manual set's instance behind.
    assert not compute.virtual_machine_scale_set_vms.get(group, "web", "0").latest_model_applied
    ext.begin_update(group, "web", "init", {"properties": {"typeHandlerVersion": "2.2"}}).result()
    got = ext.get(group, "web", "init")
    assert (got.type_handler_version, got.publisher) == ("2.2", "Microsoft.Azure.Extensions")
    assert [e.name for e in ext.list(group, "web")] == ["init"]
    ext.begin_delete(group, "web", "init").result()
    assert list(ext.list(group, "web")) == []

    def create(body, name="bad"):
        return lambda: sets.begin_create_or_update(group, name, body).result()

    refused(create(scale_set(sid.replace("subnets/app", "subnets/none"))), "InvalidResourceReference")
    refused(create(scale_set(sid, capacity=1001)), "InvalidParameter")
    refused(create(scale_set(sid, size="Large")), "InvalidParameter")
    flexible = scale_set(sid)
    flexible["properties"]["orchestrationMode"] = "Flexible"
    refused(create(flexible), "InvalidParameter")
    assert [s.name for s in sets.list(group)] == ["web"]
    refused(create({**scale_set(sid), "location": "westus"}, "web"), "PropertyChangeNotAllowed")


def test_instances_are_not_top_level_resources(clients, mcle):
    group, compute, network = clients
    resources = ResourceManagementClient(_UnusedCredential(), SUB, base_url=mcle, authentication_policy=_Bearer())
    sid = subnet(network, group)
    compute.virtual_machine_scale_sets.begin_create_or_update(group, "web", scale_set(sid)).result()
    listed = sorted(r.type for r in resources.resources.list_by_resource_group(group))
    assert listed == ["Microsoft.Compute/virtualMachineScaleSets", "Microsoft.Network/virtualNetworks"]
    resources.resource_groups.begin_delete(group).result()
    resources.resource_groups.create_or_update(group, {"location": "eastus"})
    assert list(compute.virtual_machine_scale_sets.list(group)) == []
    with pytest.raises(ResourceNotFoundError):
        compute.virtual_machine_scale_set_vms.get(group, "web", "0")
