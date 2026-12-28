# verifies(L2): gcp/compute: addresses.aggregatedList, autoscalers.aggregatedList, backendServices.aggregatedList, disks.aggregatedList, forwardingRules.aggregatedList, healthChecks.aggregatedList
# verifies(L2): gcp/compute: instanceGroupManagers.aggregatedList, instanceGroups.aggregatedList, instanceTemplates.aggregatedList, instances.aggregatedList, routers.aggregatedList, sslCertificates.aggregatedList
# verifies(L2): gcp/compute: subnetworks.aggregatedList, targetHttpProxies.aggregatedList, targetHttpsProxies.aggregatedList, urlMaps.aggregatedList
# verifies(L2): gcp/compute: instances.getIamPolicy, instances.setIamPolicy, instances.testIamPermissions, disks.getIamPolicy, disks.setIamPolicy, disks.testIamPermissions
# verifies(L2): gcp/compute: images.getIamPolicy, images.setIamPolicy, images.testIamPermissions, snapshots.getIamPolicy, snapshots.setIamPolicy, snapshots.testIamPermissions
# verifies(L2): gcp/compute: instanceTemplates.getIamPolicy, instanceTemplates.setIamPolicy, instanceTemplates.testIamPermissions, subnetworks.getIamPolicy, subnetworks.setIamPolicy, subnetworks.testIamPermissions
# verifies(L2): gcp/compute: backendServices.getIamPolicy, backendServices.setIamPolicy, backendServices.testIamPermissions, regionBackendServices.getIamPolicy, regionBackendServices.setIamPolicy, regionBackendServices.testIamPermissions
# verifies(L2): gcp/compute: addresses.testIamPermissions, autoscalers.testIamPermissions, firewalls.testIamPermissions, globalAddresses.testIamPermissions, healthChecks.testIamPermissions, regionHealthChecks.testIamPermissions
# verifies(L2): gcp/compute: instanceGroups.testIamPermissions, routes.testIamPermissions, urlMaps.testIamPermissions, backendServices.getHealth, regionBackendServices.getHealth
# verifies(L2): gcp/compute: instanceGroupManagers.listManagedInstances, instanceGroupManagers.listErrors, instanceGroupManagers.listPerInstanceConfigs
# verifies(L2): gcp/compute: regionInstanceGroupManagers.insert, regionInstanceGroupManagers.get, regionInstanceGroupManagers.list, regionInstanceGroupManagers.patch, regionInstanceGroupManagers.delete, regionInstanceGroupManagers.resize
# verifies(L2): gcp/compute: regionInstanceGroupManagers.setInstanceTemplate, regionInstanceGroupManagers.listManagedInstances, regionInstanceGroupManagers.listErrors, regionInstanceGroupManagers.listPerInstanceConfigs
import uuid

import pytest
import requests
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import compute_v1 as c

from conftest import start

Z = "us-central1-a"
R = "us-central1"


def mk(cls, url):
    return cls(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=url))


@pytest.fixture
def project():
    return "p" + uuid.uuid4().hex[:8]


def test_aggregated_lists(mcle, project):
    disks = mk(c.DisksClient, mcle)
    for name, zone in (("a", Z), ("b", "europe-west1-b")):
        disks.insert(project=project, zone=zone, disk_resource=c.Disk(name=name, size_gb=10)).result()
    found = {scope: [d.name for d in item.disks] for scope, item in disks.aggregated_list(project=project)}
    assert found == {f"zones/{Z}": ["a"], "zones/europe-west1-b": ["b"]}
    only = disks.aggregated_list(request={"project": project, "filter": "name = b"})
    assert [scope for scope, _ in only] == ["zones/europe-west1-b"]
    with pytest.raises(ex.BadRequest):
        list(disks.aggregated_list(request={"project": project, "filter": "sizeGb > 1"}))
    for cls in (c.AddressesClient, c.AutoscalersClient, c.BackendServicesClient, c.ForwardingRulesClient,
                c.HealthChecksClient, c.InstanceGroupManagersClient, c.InstanceGroupsClient, c.InstanceTemplatesClient,
                c.InstancesClient, c.RoutersClient, c.SslCertificatesClient, c.SubnetworksClient,
                c.TargetHttpProxiesClient, c.TargetHttpsProxiesClient, c.UrlMapsClient):
        assert list(mk(cls, mcle).aggregated_list(project=project)) == []


def test_backend_health_and_regional_managed_groups(mcle, project):
    groups = mk(c.InstanceGroupsClient, mcle)
    groups.insert(project=project, zone=Z, instance_group_resource=c.InstanceGroup(name="g")).result()
    instances = mk(c.InstancesClient, mcle)
    instances.insert(project=project, zone=Z, instance_resource=c.Instance(
        name="vm", machine_type=f"zones/{Z}/machineTypes/e2-micro",
        disks=[c.AttachedDisk(boot=True, initialize_params=c.AttachedDiskInitializeParams(disk_size_gb=10))],
        network_interfaces=[c.NetworkInterface()])).result()
    groups.add_instances(project=project, zone=Z, instance_group="g", instance_groups_add_instances_request_resource={
        "instances": [{"instance": f"projects/{project}/zones/{Z}/instances/vm"}]}).result()
    group = f"projects/{project}/zones/{Z}/instanceGroups/g"
    for cls, place in ((c.BackendServicesClient, {}), (c.RegionBackendServicesClient, {"region": R})):
        services = mk(cls, mcle)
        services.insert(project=project, backend_service_resource={"name": "s", "backends": [{"group": group}]}, **place).result()
        health = services.get_health(project=project, backend_service="s", resource_group_reference_resource={"group": group}, **place)
        assert [h.health_state for h in health.health_status] == ["HEALTHY"]
        with pytest.raises(ex.BadRequest):
            services.get_health(project=project, backend_service="s", resource_group_reference_resource={"group": group + "x"}, **place)

    templates = mk(c.InstanceTemplatesClient, mcle)
    for name in ("t1", "t2"):
        templates.insert(project=project, instance_template_resource={"name": name, "properties": {
            "machine_type": "e2-micro", "disks": [{"boot": True, "initialize_params": {"disk_size_gb": 10}}],
            "network_interfaces": [{}]}}).result()
    managed = mk(c.RegionInstanceGroupManagersClient, mcle)
    managed.insert(project=project, region=R, instance_group_manager_resource={
        "name": "m", "base_instance_name": "m", "target_size": 2,
        "instance_template": f"projects/{project}/global/instanceTemplates/t1"}).result()
    at = dict(project=project, region=R, instance_group_manager="m")
    managed.resize(size=3, **at).result()
    managed.set_instance_template(region_instance_group_managers_set_template_request_resource={
        "instance_template": f"projects/{project}/global/instanceTemplates/t2"}, **at).result()
    managed.patch(instance_group_manager_resource={"description": "d"}, **at).result()
    got = managed.get(**at)
    assert got.target_size == 3 and got.description == "d" and got.instance_template.endswith("/t2")
    assert [m.name for m in managed.list(project=project, region=R)] == ["m"]
    assert not list(managed.list_managed_instances(**at))
    assert not list(managed.list_errors(**at))
    assert not list(managed.list_per_instance_configs(**at))
    managed.delete(**at).result()

    zonal = mk(c.InstanceGroupManagersClient, mcle)
    zonal.insert(project=project, zone=Z, instance_group_manager_resource={
        "name": "z", "base_instance_name": "z", "target_size": 1,
        "instance_template": f"projects/{project}/global/instanceTemplates/t1"}).result()
    at = dict(project=project, zone=Z, instance_group_manager="z")
    assert not list(zonal.list_managed_instances(**at))
    assert not list(zonal.list_errors(**at))
    assert not list(zonal.list_per_instance_configs(**at))


@pytest.fixture(scope="module")
def enforced():
    yield from start({"MCLE_IAM": "enforce"})


def test_policy_on_a_disk_grants_that_disk_only(enforced):
    base = f"{enforced}/compute/v1/projects/iamdisks"
    admin = base + f"/zones/{Z}/disks"
    owner = {"policy": {"bindings": [{"role": "roles/owner", "members": ["allUsers"]}]}}
    assert requests.post(f"{enforced}/v1/projects/iamdisks:setIamPolicy", json=owner).ok
    for name in ("a", "b"):
        assert requests.post(admin, json={"name": name, "sizeGb": "10"}).ok
    assert requests.post(f"{admin}/a/setIamPolicy", json=owner).ok
    assert requests.post(f"{enforced}/v1/projects/iamdisks:setIamPolicy", json={"policy": {}}).ok
    assert requests.get(f"{admin}/a").status_code == 200
    assert requests.get(f"{admin}/b").status_code == 403


def test_resource_policies(mcle, project):
    disks = mk(c.DisksClient, mcle)
    disks.insert(project=project, zone=Z, disk_resource=c.Disk(name="d", size_gb=10)).result()
    mk(c.SnapshotsClient, mcle).insert(project=project, snapshot_resource={"name": "s", "source_disk": f"projects/{project}/zones/{Z}/disks/d"}).result()
    mk(c.ImagesClient, mcle).insert(project=project, image_resource={"name": "i", "source_disk": f"projects/{project}/zones/{Z}/disks/d"}).result()
    mk(c.InstanceTemplatesClient, mcle).insert(project=project, instance_template_resource={"name": "t", "properties": {
        "machine_type": "e2-micro", "disks": [{"boot": True, "initialize_params": {"disk_size_gb": 10}}], "network_interfaces": [{}]}}).result()
    mk(c.SubnetworksClient, mcle).insert(project=project, region=R, subnetwork_resource={
        "name": "n", "ip_cidr_range": "10.1.0.0/24", "network": f"projects/{project}/global/networks/default"}).result()
    mk(c.InstancesClient, mcle).insert(project=project, zone=Z, instance_resource=c.Instance(
        name="vm", machine_type=f"zones/{Z}/machineTypes/e2-micro",
        disks=[c.AttachedDisk(boot=True, initialize_params=c.AttachedDiskInitializeParams(disk_size_gb=10))],
        network_interfaces=[c.NetworkInterface()])).result()
    mk(c.BackendServicesClient, mcle).insert(project=project, backend_service_resource={"name": "b"}).result()
    mk(c.RegionBackendServicesClient, mcle).insert(project=project, region=R, backend_service_resource={"name": "b"}).result()
    policy = {"policy": {"bindings": [{"role": "roles/owner", "members": ["allUsers"]}]}}
    cases = [(c.DisksClient, {"zone": Z}, "d", "zone"), (c.InstancesClient, {"zone": Z}, "vm", "zone"),
             (c.ImagesClient, {}, "i", "global"), (c.SnapshotsClient, {}, "s", "global"),
             (c.InstanceTemplatesClient, {}, "t", "global"), (c.BackendServicesClient, {}, "b", "global"),
             (c.SubnetworksClient, {"region": R}, "n", "region"), (c.RegionBackendServicesClient, {"region": R}, "b", "region")]
    for cls, place, name, scope in cases:
        client = mk(cls, mcle)
        body = f"{scope}_set_policy_request_resource"
        client.set_iam_policy(project=project, resource=name, **{body: policy}, **place)
        assert client.get_iam_policy(project=project, resource=name, **place).bindings[0].role == "roles/owner"
        # The oldest supported client has no test_iam_permissions for backend services.
        if hasattr(client, "test_iam_permissions"):
            allowed = client.test_iam_permissions(project=project, resource=name, test_permissions_request_resource={"permissions": ["compute.disks.get"]}, **place)
            assert allowed.permissions == ["compute.disks.get"]
        else:
            where = f"regions/{place['region']}" if place else "global"
            url = f"{mcle}/compute/v1/projects/{project}/{where}/backendServices/{name}/testIamPermissions"
            assert requests.post(url, json={"permissions": ["compute.disks.get"]}).json()["permissions"] == ["compute.disks.get"]
        with pytest.raises(ex.NotFound):
            client.get_iam_policy(project=project, resource="missing", **place)


def test_permissions_of_collections_without_policies(mcle, project):
    for collection, name, scope, body in (
            ("addresses", "a", f"regions/{R}", {}), ("autoscalers", "as", f"zones/{Z}", {}),
            ("firewalls", "f", "global", {}), ("addresses", "g", "global", {}), ("healthChecks", "h", "global", {"type": "TCP"}),
            ("healthChecks", "rh", f"regions/{R}", {"type": "TCP"}), ("instanceGroups", "ig", f"zones/{Z}", {}),
            ("routes", "r", "global", {"destRange": "10.0.0.0/8", "nextHopIp": "10.0.0.1"}), ("urlMaps", "u", "global", {})):
        url = f"{mcle}/compute/v1/projects/{project}/{scope}/{collection}"
        made = requests.post(url, json={"name": name, **body})
        assert made.ok, (collection, made.text)
        r = requests.post(f"{url}/{name}/testIamPermissions", json={"permissions": ["compute.disks.get"]})
        assert r.ok, (collection, r.text)
