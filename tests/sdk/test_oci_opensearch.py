# verifies(L2): oci/opensearch: CreateOpensearchCluster, GetOpensearchCluster, ListOpensearchClusters, UpdateOpensearchCluster, DeleteOpensearchCluster
# verifies(L2): oci/opensearch: ListOpensearchVersions, GetWorkRequest
"""OCI Search with OpenSearch with the OCI SDK, without a server and with a stand-in one."""

import sys
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import oci
import pytest
import requests
from conftest import start
from test_aws_opensearch import removals, stand_in
from test_oci_iam import TENANCY
from test_oci_iam_compartments import Tenant, enforce

M = oci.opensearch.models
NO_RETRY = oci.retry.NoneRetryStrategy()


def api(url, tmp_path, user="ocid1.user.oc1..u"):
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric import rsa

    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / f"{uuid.uuid4().hex}.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    fingerprint = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
    config = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..mcle", "user": user,
              "fingerprint": fingerprint, "key_file": str(key_file)}
    signer = oci.signer.Signer(config["tenancy"], user, fingerprint, str(key_file))
    return oci.opensearch.OpensearchClusterClient(config, signer=signer, service_endpoint=url,
                                                  retry_strategy=NO_RETRY)


def details(compartment, name="search", version="2.19.1"):
    return M.CreateOpensearchClusterDetails(
        display_name=name, compartment_id=compartment, software_version=version,
        master_node_count=1, master_node_host_type="FLEX", master_node_host_ocpu_count=1,
        master_node_host_memory_gb=20, data_node_count=2, data_node_host_type="FLEX",
        data_node_host_ocpu_count=1, data_node_host_memory_gb=20, data_node_storage_gb=50,
        opendashboard_node_count=1, opendashboard_node_host_ocpu_count=1, opendashboard_node_host_memory_gb=8,
        vcn_id="ocid1.vcn.oc1..v", subnet_id="ocid1.subnet.oc1..s", vcn_compartment_id=compartment,
        subnet_compartment_id=compartment, freeform_tags={"env": "t"})


def created(client, response):
    """The cluster a create's work request names, once it has finished."""
    request = response.headers["opc-work-request-id"]
    deadline = time.time() + 30
    while True:
        work = client.get_work_request(request).data
        if work.status != "IN_PROGRESS":
            break
        assert time.time() < deadline, work
        time.sleep(0.2)
    assert work.operation_type == "CREATE_OPENSEARCH_CLUSTER" and work.resources[0].action_type == "CREATED"
    return client.get_opensearch_cluster(work.resources[0].identifier).data, work


def test_cluster_lifecycle(mcle, tmp_path):
    client = api(mcle, tmp_path)
    compartment = "ocid1.compartment.oc1.." + uuid.uuid4().hex[:8]
    cluster, work = created(client, client.create_opensearch_cluster(details(compartment)))
    assert work.status == "SUCCEEDED" and cluster.lifecycle_state == "ACTIVE"
    assert cluster.software_version == "2.19.1" and cluster.total_storage_gb == 100
    assert cluster.opensearch_fqdn.endswith(".oraclecloud.com") and cluster.opensearch_private_ip
    listed = client.list_opensearch_clusters(compartment).data.items
    assert [c.id for c in listed] == [cluster.id]
    assert client.list_opensearch_clusters(compartment, display_name="other").data.items == []

    client.update_opensearch_cluster(cluster.id, M.UpdateOpensearchClusterDetails(display_name="renamed"))
    assert client.get_opensearch_cluster(cluster.id).data.display_name == "renamed"
    versions = client.list_opensearch_versions(compartment).data.items
    assert "3.2.0" in [v.version for v in versions]
    with pytest.raises(oci.exceptions.ServiceError) as e:
        client.create_opensearch_cluster(details(compartment, version="1.2.3"))
    assert e.value.status == 400

    client.delete_opensearch_cluster(cluster.id)
    assert client.get_opensearch_cluster(cluster.id).data.lifecycle_state == "DELETED"
    assert client.list_opensearch_clusters(compartment).data.items == []


class Healthy(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        self.send_response(200)
        self.send_header("content-length", "2")
        self.end_headers()
        self.wfile.write(b"{}")

    def log_message(self, *args):
        pass


def test_a_cluster_points_at_an_external_server(tmp_path):
    server = ThreadingHTTPServer(("127.0.0.1", 0), Healthy)
    server.handle_error = lambda *args: None
    threading.Thread(target=server.serve_forever, daemon=True).start()
    port = server.server_address[1]
    running = start({"MCLE_EXTERNAL_OPENSEARCH_URL": f"http://127.0.0.1:{port}"})
    try:
        client = api(next(running), tmp_path)
        compartment = "ocid1.compartment.oc1..c"
        cluster, work = created(client, client.create_opensearch_cluster(details(compartment)))
        assert work.status == "SUCCEEDED", cluster.lifecycle_details
        assert cluster.opensearch_fqdn == f"127.0.0.1:{port}" and cluster.opensearch_private_ip == "127.0.0.1"
        # The one server serves one cluster.
        second, work = created(client, client.create_opensearch_cluster(details(compartment, "two")))
        assert (work.status, second.lifecycle_state) == ("FAILED", "FAILED")
        assert "serves one cluster" in second.lifecycle_details
    finally:
        next(running, None)
        server.shutdown()


@pytest.mark.skipif(sys.platform != "linux", reason="each cluster has a loopback address of its own")
def test_a_container_per_cluster_goes_on_delete_and_reset(tmp_path):
    server = ThreadingHTTPServer(("0.0.0.0", 0), Healthy)
    server.handle_error = lambda *args: None
    threading.Thread(target=server.serve_forever, daemon=True).start()
    cli, calls = stand_in(tmp_path, server.server_address[1])
    running = start({"MCLE_SIDECARS": str(cli)})
    try:
        url = next(running)
        client = api(url, tmp_path)
        compartment = "ocid1.compartment.oc1..c"
        one, _ = created(client, client.create_opensearch_cluster(details(compartment)))
        two, _ = created(client, client.create_opensearch_cluster(details(compartment, "two", "3.2.0")))
        assert one.lifecycle_state == two.lifecycle_state == "ACTIVE", (one.lifecycle_details, calls())
        assert one.opensearch_private_ip.startswith("127.0.0.") and one.opensearch_private_ip != two.opensearch_private_ip
        runs = [c for c in calls() if c.startswith("run ")]
        assert [c.split()[-1] for c in runs] == ["opensearchproject/opensearch:2.19.9",
                                                 "opensearchproject/opensearch:3.10.1"]
        assert all(":9200:9200" in c for c in runs), runs
        client.delete_opensearch_cluster(one.id)
        removals(calls, 1)
        requests.post(f"{url}/_mcle/reset").raise_for_status()
        removals(calls, 2)
    finally:
        next(running, None)
        server.shutdown()


def test_opensearch_permissions_under_enforce(tmp_path):
    for url in start():
        tenant = Tenant(url, tmp_path)
        allowed = tenant.compartment(TENANCY, "search")
        sibling = tenant.compartment(TENANCY, "other")

        def client(name, *statements):
            config, signer = tenant.principal(name, *statements)
            return oci.opensearch.OpensearchClusterClient(config, signer=signer, service_endpoint=url,
                                                          retry_strategy=NO_RETRY)

        allow = "Allow group {group} to manage opensearch-family in compartment id " + allowed
        searchers = client("searchers", allow)
        reader = client("readers", "Allow group {group} to read opensearch-clusters in compartment id " + allowed)
        denied = client("denied", allow, "Deny group {group} to inspect opensearch-clusters in compartment id " + allowed)
        enforce(url)
        searchers.create_opensearch_cluster(details(allowed))
        cluster = reader.list_opensearch_clusters(allowed).data.items[0]
        for refused in (lambda: searchers.create_opensearch_cluster(details(sibling)),
                        lambda: reader.delete_opensearch_cluster(cluster.id),
                        lambda: denied.get_opensearch_cluster(cluster.id),
                        lambda: denied.create_opensearch_cluster(details(allowed, "two"))):
            with pytest.raises(oci.exceptions.ServiceError) as e:
                refused()
            assert e.value.status == 404 and e.value.code == "NotAuthorizedOrNotFound"
