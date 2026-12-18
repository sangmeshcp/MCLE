# verifies(L2): gcp/container: projects.locations.clusters.nodePools.create, projects.locations.clusters.nodePools.get, projects.locations.clusters.nodePools.list, projects.locations.clusters.nodePools.update, projects.locations.clusters.nodePools.delete, projects.locations.clusters.nodePools.setSize, projects.locations.clusters.nodePools.setManagement
import uuid

import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import container_v1

OP = container_v1.Operation.Type


@pytest.fixture
def gke(mcle):
    return container_v1.ClusterManagerClient(
        transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))


@pytest.fixture
def cluster(gke):
    where = f"projects/p{uuid.uuid4().hex[:8]}/locations/us-central1-a"
    gke.create_cluster(request={"parent": where, "cluster": {"name": "c"}})
    return f"{where}/clusters/c"


def add(gke, cluster, name, **kw):
    return gke.create_node_pool(request={"parent": cluster, "node_pool": {"name": name, "initial_node_count": 1, **kw}})


def test_node_pool_lifecycle(gke, cluster):
    op = add(gke, cluster, "extra", config={"machine_type": "e2-standard-2"})
    assert op.operation_type == OP.CREATE_NODE_POOL and op.status == container_v1.Operation.Status.DONE

    p = gke.get_node_pool(request={"name": f"{cluster}/nodePools/extra"})
    assert p.name == "extra" and p.config.machine_type == "e2-standard-2"
    assert p.status == container_v1.NodePool.Status.RUNNING and p.initial_node_count == 1
    assert len(p.instance_group_urls) == 1

    pools = gke.list_node_pools(request={"parent": cluster}).node_pools
    assert sorted(x.name for x in pools) == ["default-pool", "extra"]

    d = gke.delete_node_pool(request={"name": f"{cluster}/nodePools/extra"})
    assert d.operation_type == OP.DELETE_NODE_POOL
    with pytest.raises(ex.NotFound):
        gke.get_node_pool(request={"name": f"{cluster}/nodePools/extra"})
    assert [x.name for x in gke.list_node_pools(request={"parent": cluster}).node_pools] == ["default-pool"]


def test_node_pool_errors(gke, cluster):
    add(gke, cluster, "dup")
    with pytest.raises(ex.Conflict):
        add(gke, cluster, "dup")
    with pytest.raises(ex.BadRequest):
        add(gke, cluster, "")
    with pytest.raises(ex.BadRequest):
        add(gke, cluster, "Bad_Name")
    with pytest.raises(ex.NotFound):
        gke.get_node_pool(request={"name": f"{cluster}/nodePools/none"})
    with pytest.raises(ex.NotFound):
        gke.delete_node_pool(request={"name": f"{cluster}/nodePools/none"})
    with pytest.raises(ex.NotFound):
        add(gke, cluster + "x", "p")
    with pytest.raises(ex.NotFound):
        gke.list_node_pools(request={"parent": cluster + "x"})
    with pytest.raises(ex.NotFound):
        gke.set_node_pool_size(request={"name": f"{cluster}/nodePools/none", "node_count": 2})
    with pytest.raises(ex.NotFound):
        gke.set_node_pool_management(request={"name": f"{cluster}/nodePools/none", "management": {"auto_repair": True}})
    with pytest.raises(ex.NotFound):
        gke.update_node_pool(request={"name": f"{cluster}/nodePools/none", "node_version": "1.34"})


def test_default_pool_can_be_removed(gke, cluster):
    gke.delete_node_pool(request={"name": f"{cluster}/nodePools/default-pool"})
    assert list(gke.list_node_pools(request={"parent": cluster}).node_pools) == []


def test_set_size_and_management(gke, cluster):
    name = f"{cluster}/nodePools/default-pool"
    op = gke.set_node_pool_size(request={"name": name, "node_count": 4})
    assert op.operation_type == OP.SET_NODE_POOL_SIZE
    with pytest.raises(ex.BadRequest):
        gke.set_node_pool_size(request={"name": name, "node_count": -1})

    m = gke.set_node_pool_management(request={"name": name, "management": {"auto_upgrade": False, "auto_repair": False}})
    assert m.operation_type == OP.SET_NODE_POOL_MANAGEMENT
    p = gke.get_node_pool(request={"name": name})
    assert p.management.auto_upgrade is False and p.management.auto_repair is False


def test_update_node_pool(gke, cluster):
    name = f"{cluster}/nodePools/default-pool"
    op = gke.update_node_pool(request={"name": name, "node_version": "1.34.1-gke.100", "image_type": "UBUNTU_CONTAINERD"})
    assert op.operation_type == OP.UPGRADE_NODES
    p = gke.get_node_pool(request={"name": name})
    assert p.version == "1.34.1-gke.100" and p.config.image_type == "UBUNTU_CONTAINERD"

    gke.update_node_pool(request={"name": name, "node_version": "1.34.1-gke.100", "labels": {"labels": {"tier": "web"}}})
    assert dict(gke.get_node_pool(request={"name": name}).config.labels) == {"tier": "web"}
