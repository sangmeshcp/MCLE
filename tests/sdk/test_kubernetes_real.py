"""Real Kubernetes on a real container engine (the `sidecars` CI job sets MCLE_TEST_SIDECARS): a
cluster on every cloud, its credentials the way that cloud hands them out, and the official
Kubernetes client. Every failure message carries the CLI's stderr and the containers' logs."""
import base64
import os
import subprocess
import uuid

import pytest
import yaml

from compute_fake import until
from conftest import start
from kube_clouds import (AKS_RG, aks_client, aks_create, eks_client, eks_create, eks_token, gke_client, gke_create,
                         ibm_bearer, iks, iks_cluster, iks_create, iks_kubeconfig, oke_clients, oke_create, oke_token)

REAL = os.environ.get("MCLE_TEST_SIDECARS")
pytestmark = pytest.mark.skipif(not REAL, reason="set MCLE_TEST_SIDECARS=docker or podman")
LABELLED = ["ps", "-aq", "--filter", "label=mcle.sidecar=1"]
PAUSE = "rancher/mirrored-pause:3.6"


def cli(*args):
    out = subprocess.run([REAL, *args], capture_output=True, text=True, timeout=120)
    return out.stdout + (f"\n[{REAL} {args[0]} failed] {out.stderr}" if out.returncode else out.stderr)


def diagnose():
    found = [f"--- {c}: {cli('inspect', '-f', '{{json .State}}', c)}{cli('logs', '--tail', '60', c)}"
             for c in cli(*LABELLED).split()]
    return "\n".join([cli("ps", "-a"), cli("network", "ls"), *found])


def wait(check, what, seconds=300):
    seen = []

    def once():
        try:
            got = check()
        except Exception as e:  # reported with the engine's view below
            seen.append(repr(e))
            return None
        seen.append(repr(got))
        return got

    try:
        return until(once, what, seconds)
    except AssertionError:
        raise AssertionError(f"timed out waiting for {what}; last: {seen[-1:]}\n{diagnose()}") from None


def serve(extra=None):
    server = start({"MCLE_SIDECARS": REAL, "MCLE_KUBERNETES": "1", **(extra or {})})
    yield next(server)
    next(server, None)
    assert cli(*LABELLED).strip() == "", f"containers were left behind\n{diagnose()}"
    assert cli("network", "ls", "-q", "--filter", "label=mcle.sidecar=1").strip() == ""


def api(server, ca, tmp_path, token):
    from kubernetes import client

    config = client.Configuration()
    config.host = server if server.startswith("https://") else f"https://{server}"
    path = tmp_path / f"{uuid.uuid4().hex}.pem"
    path.write_bytes(base64.b64decode(ca))
    config.ssl_ca_cert = str(path)
    made = client.ApiClient(config)
    made.set_default_header("Authorization", f"Bearer {token}")
    return client.CoreV1Api(made)


def from_kubeconfig(text):
    from kubernetes import client, config

    return client.CoreV1Api(config.new_client_from_config_dict(yaml.safe_load(text)))


def namespace_and_pod(core, cloud):
    name = f"mcle-{uuid.uuid4().hex[:8]}"
    wait(lambda: core.create_namespace({"metadata": {"name": name}}), f"{cloud}: a namespace", 60)
    # The namespace's default service account appears a moment after it.
    wait(lambda: core.create_namespaced_pod(name, {"metadata": {"name": "p"}, "spec": {
        "containers": [{"name": "c", "image": PAUSE}]}}), f"{cloud}: a pod", 60)
    assert core.read_namespaced_pod("p", name).metadata.name == "p", cloud
    wait(lambda: core.list_node().items, f"{cloud}: a node", 60)
    return name


def refused(core):
    from kubernetes.client.exceptions import ApiException

    with pytest.raises(ApiException) as e:
        core.list_namespace()
    assert e.value.status == 401, f"{e.value}\n{diagnose()}"


def test_a_cluster_on_every_cloud(tmp_path):
    from test_gcp_iam_limits import token

    for url in serve():
        eks_create(url, "real")
        aks = aks_client(url)
        aks_poller = aks_create(aks, "real")
        at = f"projects/p{uuid.uuid4().hex[:8]}/locations/us-central1"
        gke = gke_client(url)
        gke_create(gke, at, "real")
        ce, oke, _, _ = oke_create(url, tmp_path, "real")
        ibm = ibm_bearer(url)
        iks_create(url, ibm, "real")

        def eks():
            c = eks_client(url).describe_cluster(name="real")["cluster"]
            assert c["status"] != "FAILED", c["health"]
            return c["status"] == "ACTIVE" and c

        c = wait(eks, "the EKS cluster")
        eks_api = api(c["endpoint"], c["certificateAuthority"]["data"], tmp_path, eks_token(url, "real"))
        refused(api(c["endpoint"], c["certificateAuthority"]["data"], tmp_path, "k8s-aws-v1.bm8"))
        namespace_and_pod(eks_api, "EKS")

        wait(lambda: aks_poller.done() or None, "the AKS cluster")
        assert aks_poller.result().provisioning_state == "Succeeded", diagnose()
        (kc,) = aks.managed_clusters.list_cluster_admin_credentials(AKS_RG, "real").kubeconfigs
        namespace_and_pod(from_kubeconfig(kc.value.decode()), "AKS")

        def gke_running():
            c = gke.get_cluster(request={"name": f"{at}/clusters/real"})
            assert c.status.name != "ERROR", c.status_message
            return c.status.name == "RUNNING" and c

        c = wait(gke_running, "the GKE cluster")
        access = token(url, "admin@p.iam.gserviceaccount.com")
        namespace_and_pod(api(c.endpoint, c.master_auth.cluster_ca_certificate, tmp_path, access), "GKE")

        wait(lambda: ce.get_cluster(oke).data.lifecycle_state == "ACTIVE" or None, "the OKE cluster")
        config = yaml.safe_load(ce.create_kubeconfig(oke).data.text)["clusters"][0]["cluster"]
        *_, signer = oke_clients(url, tmp_path)
        namespace_and_pod(api(config["server"], config["certificate-authority-data"], tmp_path,
                              oke_token(oke, signer)), "OKE")

        wait(lambda: iks_cluster(url, ibm, "real")["state"] == "normal" or None, "the IKS cluster")
        namespace_and_pod(from_kubeconfig(iks_kubeconfig(url, ibm, "real").text), "IKS")
        namespace_and_pod(from_kubeconfig(iks_kubeconfig(url, ibm, "real", admin=False).text), "IKS with a token")

        eks_client(url).delete_cluster(name="real")
        aks.managed_clusters.begin_delete(AKS_RG, "real", polling_interval=1).result()
        gke.delete_cluster(request={"name": f"{at}/clusters/real"})
        ce.delete_cluster(oke)
        assert iks(url, "DELETE", "/v1/clusters/real", ibm).status_code == 204
        wait(lambda: cli(*LABELLED).strip() == "" or None, "every container to go", 60)


def test_a_pod_runs_when_containers_may_reach_out(tmp_path):
    for url in serve({"MCLE_CONTAINER_EGRESS": "1"}):
        eks_create(url, "out")
        waiter = eks_client(url).get_waiter("cluster_active")
        try:
            waiter.wait(name="out", WaiterConfig={"Delay": 2, "MaxAttempts": 150})
        except Exception as e:
            raise AssertionError(f"{e}\n{diagnose()}") from None
        c = eks_client(url).describe_cluster(name="out")["cluster"]
        core = api(c["endpoint"], c["certificateAuthority"]["data"], tmp_path, eks_token(url, "out"))
        ns = namespace_and_pod(core, "EKS")
        wait(lambda: core.read_namespaced_pod("p", ns).status.phase == "Running" or None, "the pod to run", 180)
