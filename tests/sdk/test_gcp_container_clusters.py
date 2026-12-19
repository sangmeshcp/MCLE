# verifies(L2): gcp/container: projects.locations.getServerConfig, projects.locations.clusters.create, projects.locations.clusters.get, projects.locations.clusters.list, projects.locations.clusters.update, projects.locations.clusters.delete, projects.locations.clusters.setResourceLabels
import uuid

import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import container_v1


@pytest.fixture
def gke(mcle):
    return container_v1.ClusterManagerClient(
        transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))


@pytest.fixture
def where():
    return f"projects/p{uuid.uuid4().hex[:8]}/locations/us-central1"


def make(gke, where, name, **kw):
    return gke.create_cluster(request={"parent": where, "cluster": {"name": name, **kw}})


def test_cluster_lifecycle(gke, where):
    op = make(gke, where, "c1", initial_node_count=2)
    assert op.operation_type == container_v1.Operation.Type.CREATE_CLUSTER
    assert op.status == container_v1.Operation.Status.DONE

    c = gke.get_cluster(request={"name": f"{where}/clusters/c1"})
    assert c.name == "c1" and c.status == container_v1.Cluster.Status.RUNNING
    assert c.endpoint and c.current_master_version
    assert [p.name for p in c.node_pools] == ["default-pool"]
    assert c.node_pools[0].initial_node_count == 2

    make(gke, where, "c2")
    listed = gke.list_clusters(request={"parent": where})
    assert sorted(x.name for x in listed.clusters) == ["c1", "c2"]

    d = gke.delete_cluster(request={"name": f"{where}/clusters/c1"})
    assert d.operation_type == container_v1.Operation.Type.DELETE_CLUSTER
    with pytest.raises(ex.NotFound):
        gke.get_cluster(request={"name": f"{where}/clusters/c1"})
    assert [x.name for x in gke.list_clusters(request={"parent": where}).clusters] == ["c2"]


def test_cluster_errors(gke, where):
    make(gke, where, "dup")
    with pytest.raises(ex.Conflict):
        make(gke, where, "dup")
    with pytest.raises(ex.BadRequest):
        make(gke, where, "")
    with pytest.raises(ex.NotFound):
        gke.get_cluster(request={"name": f"{where}/clusters/missing"})
    with pytest.raises(ex.NotFound):
        gke.delete_cluster(request={"name": f"{where}/clusters/missing"})
    with pytest.raises(ex.NotFound):
        gke.update_cluster(request={"name": f"{where}/clusters/missing", "update": {"desired_node_version": "1.30"}})
    assert list(gke.list_clusters(request={"parent": where + "x"}).clusters) == []


def test_update_cluster(gke, where):
    make(gke, where, "up")
    name = f"{where}/clusters/up"
    op = gke.update_cluster(request={"name": name, "update": {"desired_master_version": "1.34.1-gke.100"}})
    assert op.operation_type == container_v1.Operation.Type.UPDATE_CLUSTER
    assert gke.get_cluster(request={"name": name}).current_master_version == "1.34.1-gke.100"

    gke.update_cluster(request={"name": name, "update": {"desired_logging_service": "none", "desired_monitoring_service": "none"}})
    c = gke.get_cluster(request={"name": name})
    assert c.logging_service == "none" and c.monitoring_service == "none"
    assert c.current_master_version == "1.34.1-gke.100"


def test_set_resource_labels(gke, where):
    make(gke, where, "lab")
    name = f"{where}/clusters/lab"
    fp = gke.get_cluster(request={"name": name}).label_fingerprint
    op = gke.set_labels(request={"name": name, "resource_labels": {"env": "dev", "team": "a"}, "label_fingerprint": fp})
    assert op.operation_type == container_v1.Operation.Type.SET_LABELS
    c = gke.get_cluster(request={"name": name})
    assert dict(c.resource_labels) == {"env": "dev", "team": "a"} and c.label_fingerprint != fp

    with pytest.raises(ex.Conflict):
        gke.set_labels(request={"name": name, "resource_labels": {"env": "x"}, "label_fingerprint": fp})
    assert dict(gke.get_cluster(request={"name": name}).resource_labels) == {"env": "dev", "team": "a"}

    with pytest.raises(ex.NotFound):
        gke.set_labels(request={"name": f"{where}/clusters/none", "resource_labels": {}, "label_fingerprint": fp})


def test_operation_result_and_server_config(gke, where):
    op = make(gke, where, "ops")
    assert op.name and op.status == container_v1.Operation.Status.DONE
    assert op.target_link.endswith("/clusters/ops")

    gke.delete_cluster(request={"name": f"{where}/clusters/ops"})
    cfg = gke.get_server_config(request={"name": where})
    assert cfg.default_cluster_version in cfg.valid_master_versions
    assert {c.channel.name for c in cfg.channels} == {"RAPID", "REGULAR", "STABLE"}
