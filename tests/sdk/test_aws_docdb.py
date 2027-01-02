# verifies(L2): aws/rds: CreateDBCluster, CreateDBInstance, DescribeDBClusters, DescribeDBInstances
# verifies(L2): aws/rds: DeleteDBInstance, DeleteDBCluster, CreateDBClusterParameterGroup, CreateDBSubnetGroup
# verifies(L2): aws/rds: DescribeDBEngineVersions, DescribeOrderableDBInstanceOptions, CreateDBClusterEndpoint
"""Amazon DocumentDB and Neptune with their boto3 clients, which call the RDS API. The server
tests use a stand-in container CLI; `real_` tests need a container engine and run only where
MCLE_TEST_SIDECARS names its CLI (the `sidecars` CI job)."""

import socket
import sys

import boto3
import pytest
import requests
from botocore.config import Config
from botocore.exceptions import ClientError
from conftest import start
from engine_fake import Cli
from engine_real import REAL, cli as engine, eventually, published, server as real_server

PASSWORD = "docdb-password-1"


def client(service, url, key="test"):
    return boto3.client(service, endpoint_url=url, region_name="us-east-1", aws_access_key_id=key,
                        aws_secret_access_key="test",
                        config=Config(retries={"max_attempts": 1}, read_timeout=120))


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def docdb_cluster(docdb, name="docs"):
    cluster = docdb.create_db_cluster(DBClusterIdentifier=name, Engine="docdb", MasterUsername="app",
                                      MasterUserPassword=PASSWORD)["DBCluster"]
    docdb.create_db_instance(DBInstanceIdentifier=f"{name}-1", DBClusterIdentifier=name,
                             Engine="docdb", DBInstanceClass="db.t3.medium")
    return cluster


def delete(api, name):
    api.delete_db_instance(DBInstanceIdentifier=f"{name}-1")
    api.delete_db_cluster(DBClusterIdentifier=name, SkipFinalSnapshot=True)


def test_documentdb_beside_rds(sandbox):
    url, sb = sandbox
    docdb, rds = client("docdb", url, sb["access_key"]), client("rds", url, sb["access_key"])
    docdb.create_db_cluster_parameter_group(DBClusterParameterGroupName="params",
                                            DBParameterGroupFamily="docdb5.0", Description="d")
    cluster = docdb_cluster(docdb)
    assert (cluster["Engine"], cluster["EngineVersion"], cluster["Port"]) == ("docdb", "5.0.0", 27017)
    assert cluster["DBClusterParameterGroup"] == "default.docdb5.0"
    rds.create_db_cluster(DBClusterIdentifier="sql", Engine="aurora-postgresql", MasterUsername="app",
                          MasterUserPassword="password1")

    # One API, as on AWS: both clients list every cluster, and the engine filter separates them.
    assert {c["Engine"] for c in docdb.describe_db_clusters()["DBClusters"]} == {"docdb", "aurora-postgresql"}
    only = docdb.describe_db_clusters(Filters=[{"Name": "engine", "Values": ["docdb"]}])["DBClusters"]
    assert [c["DBClusterIdentifier"] for c in only] == ["docs"]
    instance = docdb.describe_db_instances(DBInstanceIdentifier="docs-1")["DBInstances"][0]
    assert instance["Engine"] == "docdb" and "OptionGroupMemberships" not in instance

    base = {"DBClusterIdentifier": "no", "Engine": "docdb"}
    assert code(docdb.create_db_cluster, **base) == "InvalidParameterValue"
    assert code(docdb.create_db_cluster, **base, MasterUsername="app",
                MasterUserPassword="no@signs/here") == "InvalidParameterValue"
    assert code(rds.create_db_instance, DBInstanceIdentifier="alone", Engine="docdb",
                DBInstanceClass="db.t3.medium") == "InvalidParameterValue"
    assert code(rds.create_db_instance, DBInstanceIdentifier="wrong", DBClusterIdentifier="sql",
                Engine="docdb", DBInstanceClass="db.t3.medium") == "InvalidParameterCombination"

    versions = docdb.describe_db_engine_versions(Engine="docdb")["DBEngineVersions"]
    assert [v["EngineVersion"] for v in versions] == ["3.6.0", "4.0.0", "5.0.0"]
    options = docdb.describe_orderable_db_instance_options(Engine="docdb", EngineVersion="5.0.0")
    assert "db.t3.medium" in {o["DBInstanceClass"] for o in options["OrderableDBInstanceOptions"]}
    docdb.create_db_cluster_snapshot(DBClusterIdentifier="docs", DBClusterSnapshotIdentifier="snap")
    restored = docdb.restore_db_cluster_from_snapshot(DBClusterIdentifier="again", Engine="docdb",
                                                      SnapshotIdentifier="snap")["DBCluster"]
    assert (restored["Engine"], restored["MasterUsername"]) == ("docdb", "app")
    delete(docdb, "docs")


def test_neptune_cluster_records(sandbox):
    url, sb = sandbox
    neptune = client("neptune", url, sb["access_key"])
    cluster = neptune.create_db_cluster(DBClusterIdentifier="graph", Engine="neptune")["DBCluster"]
    assert (cluster["Engine"], cluster["Port"]) == ("neptune", 8182)
    assert cluster["DBClusterParameterGroup"] == "default.neptune1.4"
    neptune.create_db_instance(DBInstanceIdentifier="graph-1", DBClusterIdentifier="graph",
                               Engine="neptune", DBInstanceClass="db.r5.large")
    endpoint = neptune.create_db_cluster_endpoint(DBClusterIdentifier="graph", EndpointType="WRITER",
                                                  DBClusterEndpointIdentifier="writes")
    assert endpoint["CustomEndpointType"] == "WRITER"
    assert code(neptune.create_db_cluster, DBClusterIdentifier="no", Engine="neptune",
                MasterUsername="app", MasterUserPassword="password1") == "InvalidParameterCombination"
    neptune.create_db_cluster_snapshot(DBClusterIdentifier="graph", DBClusterSnapshotIdentifier="snap")
    restored = neptune.restore_db_cluster_from_snapshot(DBClusterIdentifier="again", Engine="neptune",
                                                        SnapshotIdentifier="snap")["DBCluster"]
    assert (restored["Engine"], restored["Port"]) == ("neptune", 8182)
    delete(neptune, "graph")


def connect(host, port):
    socket.create_connection((host, port), timeout=5).close()


@pytest.mark.skipif(sys.platform == "win32", reason="the stand-in is a script")
def test_clusters_run_in_containers_with_sidecars(tmp_path):
    cli = Cli(tmp_path)
    server = start({"MCLE_SIDECARS": str(cli.path), "MCLE_SIDECAR_TIMEOUT": "20"})
    url = next(server)
    try:
        docdb, neptune = client("docdb", url), client("neptune", url)
        cluster = docdb_cluster(docdb)
        run = cli.entries("run")[-1]
        assert run["run"] == "ghcr.io/documentdb/documentdb/documentdb-local:pg17-1.3.0"
        assert run["env"]["USERNAME"] == "app" and run["env"]["PASSWORD"] == PASSWORD
        assert run["env"]["DOCUMENTDB_USAGE_TELEMETRY"] == "false"
        assert run["env"]["NO_ANALYTICS"] == run["env"]["DO_NOT_TRACK"] == "1"
        assert not any(PASSWORD in line for line in cli.commands())
        assert cluster["Endpoint"] == "127.0.0.1"
        connect(cluster["Endpoint"], cluster["Port"])
        member = docdb.describe_db_instances(DBInstanceIdentifier="docs-1")["DBInstances"][0]
        assert member["Endpoint"]["Port"] == cluster["Port"]
        assert len(cli.entries("run")) == 1
        assert code(docdb.modify_db_cluster, DBClusterIdentifier="docs",
                    MasterUserPassword="another-password") == "InvalidParameterCombination"

        graph = neptune.create_db_cluster(DBClusterIdentifier="graph", Engine="neptune")["DBCluster"]
        run = cli.entries("run")[-1]
        assert run["run"] == "arcadedata/arcadedb:26.12.1"
        assert "GremlinServerPlugin" in run["env"]["ARCADEDB_SETTINGS"]
        published = [a for a in cli.entries("argv") if a["argv"][0] == "run"][-1]["argv"]
        assert [p.rsplit(":", 1)[1] for p in published if p.startswith("127.0.0.1:")] == ["8182", "2480", "7687"]
        connect(graph["Endpoint"], graph["Port"])
        assert code(neptune.create_db_cluster, DBClusterIdentifier="iam", Engine="neptune",
                    EnableIAMDatabaseAuthentication=True) == "InvalidParameterCombination"

        delete(docdb, "docs")
        neptune.delete_db_cluster(DBClusterIdentifier="graph", SkipFinalSnapshot=True)
        assert cli.removed() >= {e["id"] for e in cli.entries("run")}
    finally:
        next(server, None)


def mongo_hello(host, port):
    """A MongoDB `hello` as one OP_MSG. No MongoDB client is among the test requirements, so
    this checks that the server speaks the protocol; it inserts and finds nothing."""
    fields = b"\x10hello\0" + (1).to_bytes(4, "little") + b"\x02$db\0" + (6).to_bytes(4, "little") + b"admin\0"
    document = (len(fields) + 5).to_bytes(4, "little") + fields + b"\0"
    body = bytes(5) + document
    header = b"".join(n.to_bytes(4, "little") for n in (16 + len(body), 1, 0, 2013))
    with socket.create_connection((host, port), timeout=15) as s:
        s.sendall(header + body)
        reply = b""
        while len(reply) < 4 or len(reply) < int.from_bytes(reply[:4], "little"):
            got = s.recv(4096)
            assert got, f"the server closed the connection: {reply!r}"
            reply += got
    return reply


@pytest.mark.skipif(not REAL, reason="set MCLE_TEST_SIDECARS to run containers")
def test_real_documentdb_cluster():
    for url in real_server():
        docdb = client("docdb", url)
        cluster = docdb_cluster(docdb)
        reply = eventually(lambda: mongo_hello(cluster["Endpoint"], cluster["Port"]))
        assert b"maxWireVersion" in reply, reply
        container, _ = published(cluster["Port"], 10260)
        assert "DOCUMENTDB_USAGE_TELEMETRY=false" in engine("inspect", "-f", "{{json .Config.Env}}", container)
        delete(docdb, "docs")


@pytest.mark.skipif(not REAL, reason="set MCLE_TEST_SIDECARS to run containers")
def test_real_neptune_cluster():
    for url in real_server():
        neptune = client("neptune", url)
        graph = neptune.create_db_cluster(DBClusterIdentifier="graph", Engine="neptune")["DBCluster"]
        _, http = published(graph["Port"], 2480)

        def run(language, command):
            response = requests.post(f"http://127.0.0.1:{http}/api/v1/command/graph",
                                     json={"language": language, "command": command},
                                     auth=("root", "mcle-neptune-local"), timeout=30)
            assert response.status_code == 200, response.text
            return response.json()["result"]

        eventually(lambda: run("opencypher", "CREATE (n:Person {name: 'ada'}) RETURN n"))
        assert run("opencypher", "MATCH (n:Person) RETURN n.name AS name") == [{"name": "ada"}]
        assert run("gremlin", "g.V().hasLabel('Person').count()")
        neptune.delete_db_cluster(DBClusterIdentifier="graph", SkipFinalSnapshot=True)
