# verifies(L2): aws/eks: CreateCluster, DescribeCluster, DeleteCluster, CreateNodegroup, DeleteNodegroup
# verifies(L2): azure/containerservice: ManagedClusters_CreateOrUpdate, ManagedClusters_ListClusterAdminCredentials
# verifies(L2): gcp/container: projects.locations.clusters.create, projects.locations.clusters.get, projects.locations.operations.get
# verifies(L2): oci/containerengine: CreateCluster, GetCluster, CreateKubeconfig, GetWorkRequest
# verifies(L1): ibm/containers: get_rbac_status
"""Kubernetes with `--kubernetes` (RFC 0009) against a stand-in container CLI: what starts, what
each cloud reports, its credentials and tokens, and what is left behind. Real clusters are in
test_kubernetes_real.py."""
import base64
import io
import json
import os
import re
import uuid
import zipfile

import pytest
import requests
import yaml
from azure.core.exceptions import HttpResponseError
from botocore.exceptions import ClientError

from compute_fake import emulator, linux, until
from kube_clouds import (AKS_RG, AKS_SUB, aks_client, aks_create, eks_client, eks_create, eks_token, gke_client,
                         gke_create, ibm_bearer, iks, iks_cluster, iks_create, iks_kubeconfig, oke_clients,
                         oke_create, oke_token)

pytestmark = linux
ON = {"MCLE_KUBERNETES": "1"}
IMAGE = "rancher/k3s:v1.37.4-k3s1"
CA = base64.b64encode(b"fake-ca").decode()


@pytest.fixture
def mcle(tmp_path):
    yield from emulator(tmp_path, ON)


def where():
    return f"projects/p{uuid.uuid4().hex[:8]}/locations/us-central1"


def clusters_started(e):
    return [line for line in e.commands("run ") if IMAGE in line]


def webhook(e, n=-1):
    """The token review address the `n`th cluster's API server was given."""
    mounted = re.search(r"--volume=(\S+):/etc/mcle:ro", clusters_started(e)[n]).group(1)
    with open(os.path.join(mounted, "webhook.yaml")) as f:
        return yaml.safe_load(f)["clusters"][0]["cluster"]["server"]


def review(e, token, n=-1):
    """What the API server is told about `token`: the user's groups, or None."""
    r = requests.post(f"{webhook(e, n)}?timeout=30s", json={
        "apiVersion": "authentication.k8s.io/v1", "kind": "TokenReview", "spec": {"token": token}})
    assert r.status_code == 200, r.text
    status = r.json()["status"]
    return status["user"]["groups"] if status["authenticated"] else None


def eks_status(url, name):
    return eks_client(url).describe_cluster(name=name)["cluster"]


def eks_active(url, name):
    return until(lambda: (c := eks_status(url, name))["status"] == "ACTIVE" and c, "the EKS cluster")


def test_without_the_flag_nothing_privileged_starts(tmp_path):
    for e in emulator(tmp_path):
        assert eks_create(e.url, "plain")["status"] == "ACTIVE"
        assert eks_status(e.url, "plain")["endpoint"].endswith(".eks.amazonaws.com")
        aks = aks_client(e.url)
        assert aks_create(aks, "plain").result().provisioning_state == "Succeeded"
        gke, at = gke_client(e.url), where()
        gke_create(gke, at, "plain")
        assert gke.get_cluster(request={"name": f"{at}/clusters/plain"}).status.name == "RUNNING"
        ce, cid, _, _ = oke_create(e.url, tmp_path, "plain")
        assert ce.get_cluster(cid).data.lifecycle_state == "ACTIVE"
        admin = ibm_bearer(e.url)
        iks_create(e.url, admin, "plain")
        assert iks_cluster(e.url, admin, "plain")["state"] == "normal"
        assert iks_kubeconfig(e.url, admin, "plain").status_code == 501
        assert not [line for line in e.commands() if "--privileged" in line or "k3s" in line]
        assert e.commands("run ") == [] and e.commands("network create") == []


def test_the_flag_needs_sidecars():
    import subprocess

    from conftest import _binary

    env = {k: v for k, v in os.environ.items() if k != "MCLE_SIDECARS"}
    out = subprocess.run([_binary(), "start", "--port", "0", "--kubernetes"], env=env, capture_output=True,
                         text=True, timeout=30)
    assert out.returncode != 0 and "--kubernetes needs --sidecars" in out.stderr, out.stderr


def test_eks_cluster_runs_until_deleted(mcle):
    name = "prod-secret-name"
    made = eks_create(mcle.url, name)
    assert made["status"] == "CREATING" and "endpoint" not in made
    c = eks_active(mcle.url, name)
    assert re.fullmatch(r"https://127\.0\.0\.1:\d+", c["endpoint"])
    assert c["certificateAuthority"]["data"] == CA and c["version"]

    (run,) = clusters_started(mcle)
    for want in ["--privileged", "--pull=never", "--tmpfs=/run", "--entrypoint=/bin/sh", "--memory=4096m"]:
        assert want in run.split(), run
    assert name not in run, "a request value reached the privileged container's command line"
    assert " -p " not in run, "the API port is forwarded by MCLE, not published"
    assert mcle.commands("network create")[0].count("--internal") == 1
    kubeconfig_data = base64.b64encode(b"fake-key").decode()
    assert kubeconfig_data not in mcle.state().decode()

    waiter = eks_client(mcle.url).get_waiter("cluster_active")
    waiter.wait(name=name, WaiterConfig={"Delay": 1, "MaxAttempts": 5})
    eks_client(mcle.url).delete_cluster(name=name)
    until(lambda: mcle.removed(), "the container to go")


def test_node_group_names_and_labels_reach_the_node(mcle):
    eks_create(mcle.url, "labelled")
    eks_active(mcle.url, "labelled")
    eks = eks_client(mcle.url)
    eks.create_nodegroup(clusterName="labelled", nodegroupName="workers", subnets=["subnet-1"],
                         nodeRole="arn:aws:iam::000000000000:role/node", labels={"team": "blue", "bad key": "x"})

    def labelled(*want):
        lines = [line for line in mcle.commands("exec ") if "kubectl label node --all --overwrite" in line]
        return lines and lines[-1].split("--overwrite ")[1].split() == list(want) and lines

    until(lambda: labelled("eks.amazonaws.com/nodegroup=workers", "team=blue"), "the node group's labels")
    eks.delete_nodegroup(clusterName="labelled", nodegroupName="workers")
    until(lambda: labelled("eks.amazonaws.com/nodegroup-", "team-"), "the labels' removal")


def test_eks_tokens(mcle):
    eks_create(mcle.url, "a")
    eks_active(mcle.url, "a")
    assert review(mcle, eks_token(mcle.url, "a")) == ["system:masters"]
    assert review(mcle, "k8s-aws-v1.bm90LWEtdXJs") is None
    assert review(mcle, "anything") is None
    # A presigned URL that is not GetCallerIdentity is not a token.
    other = eks_client(mcle.url, "s3").generate_presigned_url("list_buckets")
    assert review(mcle, "k8s-aws-v1." + base64.urlsafe_b64encode(other.encode()).decode().rstrip("=")) is None


def test_aks_cluster_and_its_credentials(mcle):
    aks = aks_client(mcle.url)
    created = aks_create(aks, "k").result()
    assert created.provisioning_state == "Succeeded"
    assert aks.managed_clusters.get(AKS_RG, "k").provisioning_state == "Succeeded"
    for call, user in [(aks.managed_clusters.list_cluster_admin_credentials, "clusterAdmin"),
                       (aks.managed_clusters.list_cluster_user_credentials, "clusterUser")]:
        (kc,) = call(AKS_RG, "k").kubeconfigs
        config = yaml.safe_load(kc.value.decode())
        assert kc.name == user and config["users"][0]["name"] == f"{user}_{AKS_RG}_k"
        assert config["clusters"][0]["cluster"]["server"].startswith("https://127.0.0.1:")
        assert config["users"][0]["user"]["client-key-data"] == base64.b64encode(b"fake-key").decode()
    with pytest.raises(HttpResponseError) as err:
        aks.managed_clusters.list_cluster_monitoring_user_credentials(AKS_RG, "k")
    assert err.value.status_code == 501
    assert review(mcle, "e30.eyJvaWQiOiJ0ZXN0In0.") is None, "AKS has certificates, not tokens"

    # Deleting the resource group takes the cluster with it.
    requests.delete(f"{mcle.url}/subscriptions/{AKS_SUB}/resourcegroups/{AKS_RG}?api-version=2024-03-01",
                    headers={"Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."}).raise_for_status()
    until(lambda: mcle.removed(), "the container to go")


def test_gke_cluster_operation_and_token(mcle):
    gke, at = gke_client(mcle.url), where()
    op = gke_create(gke, at, "c")
    assert op.status.name == "RUNNING"
    name = f"{at}/operations/{op.name}"
    until(lambda: gke.get_operation(request={"name": name}).status.name == "DONE", "the operation")
    c = gke.get_cluster(request={"name": f"{at}/clusters/c"})
    assert c.status.name == "RUNNING" and re.fullmatch(r"127\.0\.0\.1:\d+", c.endpoint)
    assert c.master_auth.cluster_ca_certificate == CA
    assert review(mcle, "ya29.any-token") == ["system:masters"]
    assert review(mcle, "a\r\nx-mcle-sandbox: other") is None
    gke.delete_cluster(request={"name": f"{at}/clusters/c"})
    until(lambda: mcle.removed(), "the container to go")


def test_oke_cluster_work_request_kubeconfig_and_token(mcle, tmp_path):
    ce, cid, work, _ = oke_create(mcle.url, tmp_path, "o")
    until(lambda: ce.get_work_request(work).data.status == "SUCCEEDED", "the work request")
    c = ce.get_cluster(cid).data
    assert c.lifecycle_state == "ACTIVE" and c.endpoints.kubernetes.startswith("127.0.0.1:")
    config = yaml.safe_load(ce.create_kubeconfig(cid).data.text)
    assert config["clusters"][0]["cluster"] == {
        "server": f"https://{c.endpoints.kubernetes}", "certificate-authority-data": CA}
    exec_args = config["users"][0]["user"]["exec"]["args"]
    assert exec_args[:4] == ["ce", "cluster", "generate-token", "--cluster-id"] and cid in exec_args

    *_, signer = oke_clients(mcle.url, tmp_path)
    assert review(mcle, oke_token(cid, signer)) == ["system:masters"]
    assert review(mcle, oke_token(cid + "x", signer)) is None, "a token for another cluster"
    ce.delete_cluster(cid)
    assert ce.get_cluster(cid).data.lifecycle_state == "DELETED"
    until(lambda: mcle.removed(), "the container to go")


def test_iks_cluster_kubeconfigs_and_token(mcle):
    admin = ibm_bearer(mcle.url)
    cid = iks_create(mcle.url, admin, "ik")
    until(lambda: iks_cluster(mcle.url, admin, "ik")["state"] == "normal", "the IKS cluster")
    c = iks_cluster(mcle.url, admin, cid)
    assert c["masterURL"].startswith("https://127.0.0.1:") and c["serviceEndpoints"]["publicServiceEndpointURL"]
    assert [x["id"] for x in iks(mcle.url, "GET", "/v2/vpc/getClusters", admin).json()] == [cid]
    assert iks(mcle.url, "GET", "/v2/vpc/getCluster?cluster=ik", admin).json()["id"] == cid
    assert iks(mcle.url, "GET", "/v2/getRBACStatus?cluster=ik", admin).json()["synchronized"]

    archive = zipfile.ZipFile(io.BytesIO(iks_kubeconfig(mcle.url, admin, "ik", format="zip").content))
    assert archive.testzip() is None
    assert sorted(archive.namelist()) == ["admin-key.pem", "admin.pem", "ca.pem", "kube-config-ik.yaml"]
    assert archive.read("ca.pem") == b"fake-ca"
    config = yaml.safe_load(archive.read("kube-config-ik.yaml"))
    assert "client-certificate-data" in config["users"][0]["user"]

    config = yaml.safe_load(iks_kubeconfig(mcle.url, admin, "ik", admin=False).text)
    token = config["users"][0]["user"]["token"]
    assert review(mcle, token) == ["system:masters"]

    assert iks(mcle.url, "DELETE", "/v1/clusters/ik", admin).status_code == 204
    until(lambda: mcle.removed(), "the container to go")


def test_a_failed_start_reaches_each_clouds_failed_state(tmp_path):
    for e in emulator(tmp_path, ON):
        (tmp_path / "k3s-fails").write_text("")
        eks_create(e.url, "bad")
        c = until(lambda: (c := eks_status(e.url, "bad"))["status"] == "FAILED" and c, "EKS to fail")
        assert "cpuset cgroup" in c["health"]["issues"][0]["message"]

        aks = aks_client(e.url)
        with pytest.raises(HttpResponseError):
            aks_create(aks, "bad").result()
        got = aks.managed_clusters.get(AKS_RG, "bad")
        assert got.provisioning_state == "Failed"
        with pytest.raises(HttpResponseError) as err:
            aks.managed_clusters.list_cluster_admin_credentials(AKS_RG, "bad")
        assert err.value.status_code == 409 and "cpuset" in err.value.message

        gke, at = gke_client(e.url), where()
        op = gke_create(gke, at, "bad")
        done = until(lambda: (o := gke.get_operation(request={"name": f"{at}/operations/{op.name}"})
                              ).status.name == "DONE" and o, "the GKE operation")
        assert "cpuset" in done.error.message
        assert gke.get_cluster(request={"name": f"{at}/clusters/bad"}).status.name == "ERROR"

        ce, cid, work, compartment = oke_create(e.url, tmp_path, "bad")
        until(lambda: ce.get_work_request(work).data.status == "FAILED", "the OKE work request")
        assert "cpuset" in ce.list_work_request_errors(compartment, work).data[0].message
        assert ce.get_cluster(cid).data.lifecycle_state == "FAILED"

        admin = ibm_bearer(e.url)
        iks_create(e.url, admin, "bad")
        until(lambda: iks_cluster(e.url, admin, "bad")["state"] == "deploy_failed", "the IKS cluster")
        # Every failed container is gone while its cluster is still there.
        until(lambda: len(e.removed()) == 5, "the containers to go")


def test_a_cluster_is_creating_until_readyz_answers(mcle, tmp_path):
    (tmp_path / "notready").write_text("")
    eks_create(mcle.url, "slow")
    until(lambda: mcle.commands("exec "), "a readiness probe")
    assert eks_status(mcle.url, "slow")["status"] == "CREATING"
    (tmp_path / "notready").unlink()
    eks_active(mcle.url, "slow")


def test_reset_and_sandbox_removal_take_containers(mcle):
    eks_create(mcle.url, "r")
    eks_active(mcle.url, "r")
    mcle.post("/_mcle/reset")
    until(lambda: mcle.removed(), "the container to go")


def test_imported_state_starts_the_clusters_again(mcle):
    eks_create(mcle.url, "kept")
    eks_active(mcle.url, "kept")
    saved = mcle.state()
    mcle.post("/_mcle/reset")
    until(lambda: mcle.removed(), "the container to go")
    mcle.post("/_mcle/state/import", saved)
    eks_active(mcle.url, "kept")
    assert len(clusters_started(mcle)) == 2
