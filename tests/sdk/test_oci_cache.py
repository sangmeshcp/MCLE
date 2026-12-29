# verifies(L2): oci/redis: CreateRedisCluster, GetRedisCluster, ListRedisClusters, UpdateRedisCluster, DeleteRedisCluster
# verifies(L2): oci/redis: ChangeRedisClusterCompartment, ListRedisClusterNodes
# verifies(L2): oci/redis: GetWorkRequest, ListWorkRequests, ListWorkRequestErrors, ListWorkRequestLogs
"""OCI Cache with the OCI SDK, without a server and with a real Redis-compatible one."""
import shutil
import socket
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor

import oci
import pytest
import redis
from conftest import start
from test_oci_iam import TENANCY
from test_oci_iam_compartments import Tenant, enforce

M = oci.redis.models
NO_RETRY = oci.retry.NoneRetryStrategy()
COMP = "ocid1.compartment.oc1..cache"


def cache(config, signer, url):
    return oci.redis.RedisClusterClient(config, signer=signer, service_endpoint=url, retry_strategy=NO_RETRY)


def details(compartment, name="sessions", **kw):
    kw.setdefault("node_count", 2)
    kw.setdefault("node_memory_in_gbs", 4.0)
    kw.setdefault("software_version", "VALKEY_8_1")
    return M.CreateRedisClusterDetails(display_name=name, compartment_id=compartment,
                                       subnet_id="ocid1.subnet.oc1..s", **kw)


def refused(status, call):
    with pytest.raises(oci.exceptions.ServiceError) as e:
        call()
    assert e.value.status == status, e.value
    return e.value


def test_cluster_lifecycle(mcle, tmp_path):
    t = Tenant(mcle, tmp_path)
    client = cache(t.cfg, t.admin, mcle)
    made = client.create_redis_cluster(details(COMP, freeform_tags={"env": "t"}))
    cluster = made.data
    assert cluster.lifecycle_state == "ACTIVE" and cluster.cluster_mode == "NONSHARDED"
    assert cluster.primary_fqdn.endswith(".oraclecloud.com") and cluster.replicas_endpoint_ip_address
    assert len(cluster.node_collection.items) == 2
    work = client.get_work_request(made.headers["opc-work-request-id"]).data
    assert (work.status, work.operation_type) == ("SUCCEEDED", "CREATE_REDIS_CLUSTER")
    assert work.resources[0].identifier == cluster.id and work.resources[0].action_type == "CREATED"
    assert client.list_work_request_errors(work.id).data.items == []
    assert client.list_work_request_logs(work.id).data.items == []
    assert work.id in [w.id for w in client.list_work_requests(compartment_id=COMP).data.items]
    assert [c.id for c in client.list_redis_clusters(compartment_id=COMP, display_name="sessions").data.items] == [cluster.id]
    assert client.list_redis_clusters(compartment_id=COMP, display_name="other").data.items == []
    assert [n.display_name for n in client.list_redis_cluster_nodes(cluster.id).data.items] == ["sessions-0", "sessions-1"]

    refused(400, lambda: client.create_redis_cluster(details(COMP, node_count=9)))
    refused(400, lambda: client.create_redis_cluster(details(COMP, node_memory_in_gbs=1.0)))
    refused(400, lambda: client.create_redis_cluster(details(COMP, backup_id="ocid1.ocicachebackup.oc1..b")))
    refused(400, lambda: client.update_redis_cluster(cluster.id, M.UpdateRedisClusterDetails(shard_count=2)))

    # Changes to different settings of one cluster at once must all survive.
    changes = [dict(display_name="renamed"), dict(node_count=3), dict(node_memory_in_gbs=8.0),
               dict(freeform_tags={"env": "p"}), dict(software_version="VALKEY_9_2")]
    with ThreadPoolExecutor(len(changes)) as pool:
        list(pool.map(lambda c: client.update_redis_cluster(cluster.id, M.UpdateRedisClusterDetails(**c)), changes))
    got = client.get_redis_cluster(cluster.id).data
    assert (got.display_name, got.node_count, got.node_memory_in_gbs, got.software_version, got.freeform_tags) == (
        "renamed", 3, 8.0, "VALKEY_9_2", {"env": "p"})

    client.change_redis_cluster_compartment(cluster.id, M.ChangeRedisClusterCompartmentDetails(
        compartment_id="ocid1.compartment.oc1..moved"))
    assert client.list_redis_clusters(compartment_id=COMP).data.items == []
    assert client.get_redis_cluster(cluster.id).data.compartment_id == "ocid1.compartment.oc1..moved"

    sharded = client.create_redis_cluster(details(COMP, "shards", cluster_mode="SHARDED", shard_count=3)).data
    assert sharded.discovery_fqdn and len(sharded.node_collection.items) == 6

    deleted = client.delete_redis_cluster(cluster.id)
    assert client.get_work_request(deleted.headers["opc-work-request-id"]).data.resources[0].action_type == "DELETED"
    assert client.get_redis_cluster(cluster.id).data.lifecycle_state == "DELETED"
    refused(404, lambda: client.delete_redis_cluster(cluster.id))
    refused(404, lambda: client.update_redis_cluster(cluster.id, M.UpdateRedisClusterDetails(display_name="x")))


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


@pytest.mark.skipif(not shutil.which("redis-server"), reason="needs redis-server")
def test_a_cluster_points_at_an_external_server(tmp_path):
    port = free_port()
    server = subprocess.Popen(["redis-server", "--port", str(port), "--bind", "127.0.0.1", "--save", ""],
                              stdout=subprocess.DEVNULL)
    try:
        deadline = time.time() + 10
        while True:
            try:
                redis.Redis(port=port).ping()
                break
            except redis.ConnectionError:
                assert time.time() < deadline
                time.sleep(0.05)
        for url in start({"MCLE_EXTERNAL_REDIS_URL": f"redis://127.0.0.1:{port}"}):
            t = Tenant(url, tmp_path)
            cluster = cache(t.cfg, t.admin, url).create_redis_cluster(details(COMP)).data
            host, _, got = cluster.primary_fqdn.partition(":")
            assert (cluster.primary_endpoint_ip_address, int(got)) == (host, port)
            client = redis.Redis(host=host, port=int(got))
            client.set("session", "open")
            assert client.get("session") == b"open"
    finally:
        server.terminate()
        server.wait(timeout=10)


def test_cache_permissions_under_enforce(tmp_path):
    for url in start():
        tenant = Tenant(url, tmp_path)
        allowed = tenant.compartment(TENANCY, "cache")
        sibling = tenant.compartment(TENANCY, "other")

        def client(name, *statements):
            config, signer = tenant.principal(name, *statements)
            return cache(config, signer, url)

        managers = client("managers", "Allow group {group} to manage redis-family in compartment id " + allowed)
        readers = client("readers", "Allow group {group} to read redis-clusters in compartment id " + allowed)
        enforce(url)
        cluster = managers.create_redis_cluster(details(allowed)).data
        assert readers.get_redis_cluster(cluster.id).data.id == cluster.id
        assert [c.id for c in readers.list_redis_clusters(compartment_id=allowed).data.items] == [cluster.id]
        for call in (lambda: managers.create_redis_cluster(details(sibling)),
                     lambda: readers.delete_redis_cluster(cluster.id),
                     lambda: readers.update_redis_cluster(cluster.id, M.UpdateRedisClusterDetails(display_name="x")),
                     lambda: readers.create_redis_cluster(details(allowed, "two"))):
            assert refused(404, call).code == "NotAuthorizedOrNotFound"
