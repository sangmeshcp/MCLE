# verifies(L2): azure/containerservice: ManagedClusters_CreateOrUpdate, ManagedClusters_Get, ManagedClusters_UpdateTags, ManagedClusters_Delete
# verifies(L2): azure/containerservice: ManagedClusters_List, ManagedClusters_ListByResourceGroup
# verifies(L2): azure/containerservice: ManagedClusters_ListClusterUserCredentials, ManagedClusters_ListClusterAdminCredentials, ManagedClusters_ListClusterMonitoringUserCredentials
# verifies(L2): azure/containerservice: ManagedClusters_Start, ManagedClusters_Stop
import base64

import pytest
from azure.core.exceptions import ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.containerservice import ContainerServiceClient
from azure.mgmt.containerservice.models import ManagedCluster, ManagedClusterAgentPoolProfile, ManagedClusterIdentity
from azure.mgmt.resource.resources import ResourceManagementClient

SUB = "00000000-0000-0000-0000-000000000000"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def aks(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    rm = ResourceManagementClient(_UnusedCredential(), SUB, **kw)
    for rg in ("rg-aks", "rg-aks2"):
        rm.resource_groups.create_or_update(rg, {"location": "eastus"})
    return ContainerServiceClient(_UnusedCredential(), SUB, **kw)


def _cluster(prefix):
    return ManagedCluster(
        location="eastus",
        identity=ManagedClusterIdentity(type="SystemAssigned"),
        dns_prefix=prefix,
        agent_pool_profiles=[ManagedClusterAgentPoolProfile(name="sys", count=2, vm_size="Standard_D2s_v5", mode="System")],
        tags={"env": "dev"},
    )


def _with_version(cluster, version):
    cluster.kubernetes_version = version
    return cluster


def _kubeconfig(creds):
    assert len(creds.kubeconfigs) == 1
    value = creds.kubeconfigs[0].value
    return (value if isinstance(value, (bytes, bytearray)) else base64.b64decode(value)).decode()


def test_cluster_lifecycle(aks):
    c = aks.managed_clusters.begin_create_or_update("rg-aks", "k1", _cluster("k1")).result()
    assert c.name == "k1" and c.provisioning_state == "Succeeded"
    assert c.fqdn.startswith("k1-") and c.fqdn.endswith(".azmk8s.io")
    assert c.node_resource_group == "MC_rg-aks_k1_eastus"
    assert c.identity.principal_id and c.identity_profile["kubeletidentity"].client_id
    assert c.agent_pool_profiles[0].count == 2 and c.agent_pool_profiles[0].mode == "System"
    assert c.power_state.code == "Running"

    got = aks.managed_clusters.get("rg-aks", "k1")
    assert got.fqdn == c.fqdn and got.tags == {"env": "dev"}

    tagged = aks.managed_clusters.begin_update_tags("rg-aks", "k1", {"tags": {"env": "prod", "team": "a"}}).result()
    assert tagged.tags == {"env": "prod", "team": "a"} and tagged.fqdn == c.fqdn
    assert aks.managed_clusters.get("rg-aks", "k1").tags == {"env": "prod", "team": "a"}

    updated = aks.managed_clusters.begin_create_or_update("rg-aks", "k1", _with_version(_cluster("k1"), "1.32")).result()
    assert updated.kubernetes_version == "1.32" and updated.identity.principal_id == c.identity.principal_id

    aks.managed_clusters.begin_delete("rg-aks", "k1").result()
    with pytest.raises(ResourceNotFoundError):
        aks.managed_clusters.get("rg-aks", "k1")


def test_list_by_scope(aks):
    for rg, name in (("rg-aks", "list-b"), ("rg-aks", "list-a"), ("rg-aks2", "list-c")):
        aks.managed_clusters.begin_create_or_update(rg, name, _cluster(name)).result()
    assert sorted(c.name for c in aks.managed_clusters.list_by_resource_group("rg-aks")) == ["list-a", "list-b"]
    assert [c.name for c in aks.managed_clusters.list_by_resource_group("rg-aks2")] == ["list-c"]
    assert {"list-a", "list-b", "list-c"} <= {c.name for c in aks.managed_clusters.list()}


def test_credentials(aks):
    aks.managed_clusters.begin_create_or_update("rg-aks", "creds", _cluster("creds")).result()
    fqdn = aks.managed_clusters.get("rg-aks", "creds").fqdn
    user = aks.managed_clusters.list_cluster_user_credentials("rg-aks", "creds")
    admin = aks.managed_clusters.list_cluster_admin_credentials("rg-aks", "creds")
    mon = aks.managed_clusters.list_cluster_monitoring_user_credentials("rg-aks", "creds")
    assert user.kubeconfigs[0].name == "clusterUser"
    assert admin.kubeconfigs[0].name == "clusterAdmin"
    assert mon.kubeconfigs[0].name == "clusterMonitoringUser"
    for creds, who in ((user, "clusterUser"), (admin, "clusterAdmin"), (mon, "clusterMonitoringUser")):
        text = _kubeconfig(creds)
        assert f"server: https://{fqdn}:443" in text and f"name: {who}_rg-aks_creds" in text
    assert _kubeconfig(user) != _kubeconfig(admin)
    for call in (aks.managed_clusters.list_cluster_user_credentials,
                 aks.managed_clusters.list_cluster_admin_credentials,
                 aks.managed_clusters.list_cluster_monitoring_user_credentials):
        with pytest.raises(ResourceNotFoundError):
            call("rg-aks", "nope")


def test_start_stop(aks):
    aks.managed_clusters.begin_create_or_update("rg-aks", "power", _cluster("power")).result()
    aks.managed_clusters.begin_stop("rg-aks", "power").result()
    stopped = aks.managed_clusters.get("rg-aks", "power")
    assert stopped.power_state.code == "Stopped"
    assert all(p.power_state.code == "Stopped" for p in stopped.agent_pool_profiles)
    aks.managed_clusters.begin_start("rg-aks", "power").result()
    assert aks.managed_clusters.get("rg-aks", "power").power_state.code == "Running"
    with pytest.raises(ResourceNotFoundError):
        aks.managed_clusters.begin_stop("rg-aks", "nope").result()
    with pytest.raises(ResourceNotFoundError):
        aks.managed_clusters.begin_start("rg-aks", "nope").result()
