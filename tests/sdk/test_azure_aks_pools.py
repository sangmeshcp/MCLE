# verifies(L2): azure/containerservice: AgentPools_CreateOrUpdate, AgentPools_Get, AgentPools_Delete, AgentPools_List
# verifies(L2): azure/containerservice: MaintenanceConfigurations_CreateOrUpdate, MaintenanceConfigurations_Get, MaintenanceConfigurations_Delete, MaintenanceConfigurations_ListByManagedCluster
import pytest
from azure.core.exceptions import ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.containerservice import ContainerServiceClient
from azure.mgmt.containerservice.models import (
    AgentPool,
    ManagedCluster,
    ManagedClusterAgentPoolProfile,
    ManagedClusterIdentity,
    MaintenanceConfiguration,
    TimeInWeek,
)
from azure.mgmt.resource.resources import ResourceManagementClient

SUB = "00000000-0000-0000-0000-000000000000"
RG = "rg-aks-pools"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def aks(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    ResourceManagementClient(_UnusedCredential(), SUB, **kw).resource_groups.create_or_update(RG, {"location": "eastus"})
    client = ContainerServiceClient(_UnusedCredential(), SUB, **kw)
    client.managed_clusters.begin_create_or_update(
        RG,
        "k",
        ManagedCluster(
            location="eastus",
            identity=ManagedClusterIdentity(type="SystemAssigned"),
            dns_prefix="k",
            agent_pool_profiles=[ManagedClusterAgentPoolProfile(name="sys", count=1, vm_size="Standard_D2s_v5", mode="System")],
        ),
    ).result()
    return client


def test_agent_pool_lifecycle(aks):
    pools = aks.agent_pools
    assert [p.name for p in pools.list(RG, "k")] == ["sys"]

    created = pools.begin_create_or_update(
        RG, "k", "user1", AgentPool(count=3, vm_size="Standard_D4s_v5", mode="User", os_type="Linux")
    ).result()
    assert created.name == "user1" and created.count == 3 and created.mode == "User"
    assert created.vm_size == "Standard_D4s_v5" and created.provisioning_state == "Succeeded"
    assert created.power_state.code == "Running" and created.os_type == "Linux"

    assert sorted(p.name for p in pools.list(RG, "k")) == ["sys", "user1"]
    got = pools.get(RG, "k", "user1")
    assert got.count == 3 and got.id.endswith("/managedClusters/k/agentPools/user1")

    scaled = pools.begin_create_or_update(RG, "k", "user1", AgentPool(count=5, vm_size="Standard_D4s_v5", mode="User")).result()
    assert scaled.count == 5 and pools.get(RG, "k", "user1").count == 5

    inline = aks.managed_clusters.get(RG, "k")
    assert sorted(p.name for p in inline.agent_pool_profiles) == ["sys", "user1"]

    pools.begin_delete(RG, "k", "user1").result()
    assert [p.name for p in pools.list(RG, "k")] == ["sys"]
    with pytest.raises(ResourceNotFoundError):
        pools.get(RG, "k", "user1")


def test_agent_pool_missing_cluster(aks):
    with pytest.raises(ResourceNotFoundError):
        list(aks.agent_pools.list(RG, "nope"))
    with pytest.raises(ResourceNotFoundError):
        aks.agent_pools.get(RG, "nope", "np")
    with pytest.raises(ResourceNotFoundError):
        aks.agent_pools.begin_create_or_update(RG, "nope", "np", AgentPool(count=1, vm_size="Standard_D2s_v5")).result()


def test_maintenance_configurations(aks):
    mc = aks.maintenance_configurations
    assert list(mc.list_by_managed_cluster(RG, "k")) == []

    cfg = MaintenanceConfiguration(time_in_week=[TimeInWeek(day="Sunday", hour_slots=[1, 2])])
    saved = mc.create_or_update(RG, "k", "aksManagedAutoUpgradeSchedule", cfg)
    assert saved.name == "aksManagedAutoUpgradeSchedule"
    assert saved.time_in_week[0].day == "Sunday" and saved.time_in_week[0].hour_slots == [1, 2]

    mc.create_or_update(RG, "k", "default", MaintenanceConfiguration(time_in_week=[TimeInWeek(day="Monday", hour_slots=[3])]))
    assert sorted(c.name for c in mc.list_by_managed_cluster(RG, "k")) == ["aksManagedAutoUpgradeSchedule", "default"]
    assert mc.get(RG, "k", "default").time_in_week[0].day == "Monday"

    replaced = mc.create_or_update(RG, "k", "default", MaintenanceConfiguration(time_in_week=[TimeInWeek(day="Friday", hour_slots=[4])]))
    assert replaced.time_in_week[0].day == "Friday"

    mc.delete(RG, "k", "default")
    with pytest.raises(ResourceNotFoundError):
        mc.get(RG, "k", "default")
    assert [c.name for c in mc.list_by_managed_cluster(RG, "k")] == ["aksManagedAutoUpgradeSchedule"]
    with pytest.raises(ResourceNotFoundError):
        list(mc.list_by_managed_cluster(RG, "nope"))
