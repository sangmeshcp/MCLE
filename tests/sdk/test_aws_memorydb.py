# verifies(L2): aws/memorydb: CreateCluster, DescribeClusters, UpdateCluster, DeleteCluster, DescribeEngineVersions
# verifies(L2): aws/memorydb: CreateSubnetGroup, DescribeSubnetGroups, UpdateSubnetGroup, DeleteSubnetGroup
# verifies(L2): aws/memorydb: CreateParameterGroup, DescribeParameterGroups, UpdateParameterGroup, ResetParameterGroup
# verifies(L2): aws/memorydb: DeleteParameterGroup, DescribeParameters, CreateUser, DescribeUsers, UpdateUser, DeleteUser
# verifies(L2): aws/memorydb: CreateACL, DescribeACLs, UpdateACL, DeleteACL, TagResource, UntagResource, ListTags
"""Amazon MemoryDB with boto3, and its clusters with redis-py's cluster client. The server tests
use the local `redis-server` behind a stand-in container CLI; `real_` tests need a container engine
and run only where MCLE_TEST_SIDECARS names its CLI (the `sidecars` CI job)."""

import json
import os
import shutil
import sys
import time

import boto3
import pytest
import redis
import requests
from botocore.config import Config
from botocore.exceptions import ClientError
from conftest import start

REAL = os.environ.get("MCLE_TEST_SIDECARS")
SERVER = shutil.which("redis-server")
FIRST, SECOND = "first-password-0123", "second-password-456"
# A refused login shows up as either, depending on which command of the client meets it.
REFUSED = (redis.exceptions.RedisError, redis.exceptions.RedisClusterException)

STAND_IN = """#!{python}
import os, random, signal, socket, subprocess, sys, time
state = {state!r}
args = sys.argv[1:]
open(os.path.join(state, "calls"), "a").write(" ".join(args) + "\\n")
if args[0] == "run":
    # A cluster node also listens on its port plus 10000.
    for port in random.sample(range(20000, 30000), 100):
        with socket.socket() as s, socket.socket() as bus:
            try:
                s.bind(("127.0.0.1", port))
                bus.bind(("127.0.0.1", port + 10000))
                break
            except OSError:
                pass
    image = next(i for i, a in enumerate(args) if a.startswith(("valkey/", "redis:")))
    server = subprocess.Popen([{server!r}, "--port", str(port), "--bind", "127.0.0.1", "--save", "",
                               "--dir", state, "--cluster-config-file", "nodes-%d" % port, *args[image + 1:]],
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
    open(os.path.join(state, "%d.pid" % port), "w").write(str(server.pid))
    print(port)
elif args[0] == "port":
    print("127.0.0.1:" + args[1])
elif args[0] == "rm":
    for name in args[1:]:
        path = os.path.join(state, name + ".pid")
        if os.path.exists(path):
            os.kill(int(open(path).read()), signal.SIGKILL)
            os.remove(path)
"""


def client(url, service="memorydb", key="test", secret="test"):
    return boto3.client(service, endpoint_url=url, region_name="us-east-1", aws_access_key_id=key,
                        aws_secret_access_key=secret, config=Config(retries={"max_attempts": 1}))


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def cluster_client(cluster, **login):
    endpoint = cluster["ClusterEndpoint"]
    return redis.RedisCluster(host=endpoint["Address"], port=endpoint["Port"], decode_responses=True,
                              socket_timeout=10, **login)


def test_memorydb_control_plane(mcle):
    m = client(mcle)
    versions = m.describe_engine_versions(Engine="valkey")["EngineVersions"]
    assert [v["EngineVersion"] for v in versions] == ["7.2", "7.3"]
    group = m.create_subnet_group(SubnetGroupName="mdb-subnets", SubnetIds=["subnet-a", "subnet-b"])["SubnetGroup"]
    assert [s["Identifier"] for s in group["Subnets"]] == ["subnet-a", "subnet-b"]
    m.update_subnet_group(SubnetGroupName="mdb-subnets", Description="d", SubnetIds=["subnet-c"])
    assert m.describe_subnet_groups(SubnetGroupName="mdb-subnets")["SubnetGroups"][0]["Description"] == "d"

    m.create_parameter_group(ParameterGroupName="mdb-params", Family="memorydb_redis7")
    m.update_parameter_group(ParameterGroupName="mdb-params",
                             ParameterNameValues=[{"ParameterName": "timeout", "ParameterValue": "9"}])
    value = lambda: {p["Name"]: p["Value"] for p in m.describe_parameters(ParameterGroupName="mdb-params")["Parameters"]}
    assert value()["timeout"] == "9"
    m.reset_parameter_group(ParameterGroupName="mdb-params", AllParameters=True)
    assert value()["timeout"] == "0"
    names = [g["Name"] for g in m.describe_parameter_groups()["ParameterGroups"]]
    assert "mdb-params" in names and "default.memorydb-redis7" in names

    user = m.create_user(UserName="app", AccessString="on ~app:* +@all",
                         AuthenticationMode={"Type": "password", "Passwords": [FIRST]})["User"]
    assert user["Authentication"] == {"Type": "password", "PasswordCount": 1}
    assert FIRST not in str(user)
    assert code(m.create_user, UserName="bad", AccessString="on >smuggled",
                AuthenticationMode={"Type": "iam"}) == "InvalidParameterValueException"
    assert code(m.create_user, UserName="short", AccessString="on",
                AuthenticationMode={"Type": "password", "Passwords": ["short"]}) == "InvalidParameterValueException"
    acl = m.create_acl(ACLName="mdb-acl", UserNames=["app"])["ACL"]
    assert acl["UserNames"] == ["app"] and acl["Clusters"] == []
    assert code(m.create_acl, ACLName="other", UserNames=["default"]) == "InvalidParameterValueException"
    assert code(m.create_acl, ACLName="other", UserNames=["nobody"]) == "UserNotFoundFault"
    assert [a["Name"] for a in m.describe_acls()["ACLs"]] == ["open-access", "mdb-acl"]
    assert m.describe_users(UserName="default")["Users"][0]["ACLNames"] == ["open-access"]
    assert code(m.delete_user, UserName="default") == "InvalidParameterValueException"

    assert code(m.create_cluster, ClusterName="c", NodeType="db.t4g.small", ACLName="gone") == "ACLNotFoundFault"
    assert code(m.create_cluster, ClusterName="c", NodeType="db.t4g.small", ACLName="mdb-acl",
                NumShards=100000) == "InvalidParameterValueException"
    cluster = m.create_cluster(ClusterName="Cache", NodeType="db.t4g.small", ACLName="mdb-acl", NumShards=2,
                               SubnetGroupName="mdb-subnets", ParameterGroupName="mdb-params",
                               Tags=[{"Key": "env", "Value": "dev"}])["Cluster"]
    assert cluster["Name"] == "cache" and cluster["TLSEnabled"] and cluster["Engine"] == "redis"
    assert [s["Slots"] for s in cluster["Shards"]] == ["0-8191", "8192-16383"]
    assert cluster["ClusterEndpoint"]["Address"].startswith("clustercfg.cache.")
    assert code(m.create_cluster, ClusterName="cache", NodeType="db.t4g.small",
                ACLName="open-access") == "ClusterAlreadyExistsFault"
    assert "Shards" not in m.describe_clusters(ClusterName="cache")["Clusters"][0]
    updated = m.update_cluster(ClusterName="cache", Description="x", ShardConfiguration={"ShardCount": 1})["Cluster"]
    assert updated["NumberOfShards"] == 1 and updated["Description"] == "x"
    assert m.describe_acls(ACLName="mdb-acl")["ACLs"][0]["Clusters"] == ["cache"]
    assert code(m.delete_acl, ACLName="mdb-acl") == "InvalidACLStateFault"
    assert code(m.delete_subnet_group, SubnetGroupName="mdb-subnets") == "SubnetGroupInUseFault"
    assert code(m.delete_parameter_group, ParameterGroupName="mdb-params") == "InvalidParameterGroupStateFault"

    arn = cluster["ARN"]
    assert m.list_tags(ResourceArn=arn)["TagList"] == [{"Key": "env", "Value": "dev"}]
    m.tag_resource(ResourceArn=arn, Tags=[{"Key": "team", "Value": "a"}])
    left = m.untag_resource(ResourceArn=arn, TagKeys=["env"])["TagList"]
    assert left == [{"Key": "team", "Value": "a"}]

    assert m.delete_cluster(ClusterName="cache")["Cluster"]["Status"] == "deleting"
    assert code(m.describe_clusters, ClusterName="cache") == "ClusterNotFoundFault"
    m.update_acl(ACLName="mdb-acl", UserNamesToRemove=["app"])
    m.delete_user(UserName="app")
    m.delete_acl(ACLName="mdb-acl")
    m.delete_parameter_group(ParameterGroupName="mdb-params")
    m.delete_subnet_group(SubnetGroupName="mdb-subnets")


def stopped(cluster, seconds=10):
    endpoint = cluster["ClusterEndpoint"]
    probe = redis.Redis(host=endpoint["Address"], port=endpoint["Port"], socket_timeout=2)
    deadline = time.time() + seconds
    while True:
        try:
            probe.ping()
        except redis.exceptions.AuthenticationError:
            pass
        except redis.exceptions.ConnectionError:
            return
        assert time.time() < deadline, endpoint
        time.sleep(0.1)


@pytest.mark.skipif(sys.platform == "win32" or SERVER is None, reason="needs redis-server")
def test_a_cluster_serves_the_logins_of_its_acl(tmp_path):
    cli = tmp_path / "docker"
    cli.write_text(STAND_IN.format(python=sys.executable, state=str(tmp_path), server=SERVER))
    cli.chmod(0o755)
    running = start({"MCLE_SIDECARS": str(cli)})
    try:
        url = next(running)
        m = client(url)
        m.create_user(UserName="app", AccessString="on ~app:* +@all",
                      AuthenticationMode={"Type": "password", "Passwords": [FIRST]})
        m.create_acl(ACLName="mdb-acl", UserNames=["app"])
        cluster = m.create_cluster(ClusterName="one", NodeType="db.t4g.small", ACLName="mdb-acl")["Cluster"]
        app = cluster_client(cluster, username="app", password=FIRST)
        app.set("app:k", "v")
        assert app.get("app:k") == "v"
        with pytest.raises(redis.exceptions.NoPermissionError):
            app.set("other:k", "v")
        with pytest.raises(REFUSED):
            cluster_client(cluster).set("app:k", "v")

        # A second password, then the first one withdrawn.
        m.update_user(UserName="app", AuthenticationMode={"Type": "password", "Passwords": [SECOND]})
        assert cluster_client(cluster, username="app", password=SECOND).get("app:k") == "v"
        with pytest.raises(REFUSED):
            cluster_client(cluster, username="app", password=FIRST).get("app:k")

        # The open ACL lets anyone in; going back shuts them out again.
        m.update_cluster(ClusterName="one", ACLName="open-access")
        assert cluster_client(cluster).get("app:k") == "v"
        m.update_cluster(ClusterName="one", ACLName="mdb-acl")
        with pytest.raises(REFUSED):
            cluster_client(cluster).get("app:k")
        m.delete_user(UserName="app")
        with pytest.raises(REFUSED):
            cluster_client(cluster, username="app", password=SECOND).get("app:k")

        calls = (tmp_path / "calls").read_text()
        assert "valkey/valkey:7.2-alpine --cluster-enabled yes" in calls
        assert FIRST not in calls and SECOND not in calls

        second = m.create_cluster(ClusterName="two", NodeType="db.t4g.small", ACLName="open-access")["Cluster"]
        cluster_client(second).set("k", "v")
        m.delete_cluster(ClusterName="two")
        stopped(second)
        requests.post(f"{url}/_mcle/reset").raise_for_status()
        stopped(cluster)
    finally:
        next(running, None)


def test_memorydb_permissions_under_enforce():
    for url in start():
        iam = client(url, "iam")

        def user(name, *statements):
            iam.create_user(UserName=name)
            iam.put_user_policy(UserName=name, PolicyName="p", PolicyDocument=json.dumps(
                {"Version": "2012-10-17", "Statement": list(statements)}))
            made = iam.create_access_key(UserName=name)["AccessKey"]
            return client(url, key=made["AccessKeyId"], secret=made["SecretAccessKey"])

        arn = "arn:aws:memorydb:us-east-1:000000000000:"
        allow = {"Effect": "Allow", "Action": "memorydb:*",
                 "Resource": [arn + "cluster/team-*", arn + "acl/open-access"]}
        team = user("team", allow)
        denied = user("denied", allow, {"Effect": "Deny", "Action": "memorydb:DeleteCluster",
                                        "Resource": arn + "cluster/team-a"})
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"}).raise_for_status()
        team.create_cluster(ClusterName="team-a", NodeType="db.t4g.small", ACLName="open-access")
        assert team.describe_clusters(ClusterName="team-a")["Clusters"]
        refused = [
            lambda: team.create_cluster(ClusterName="other", NodeType="db.t4g.small", ACLName="open-access"),
            # The ACL the cluster would use is a resource too.
            lambda: team.create_cluster(ClusterName="team-b", NodeType="db.t4g.small", ACLName="private"),
            lambda: team.update_cluster(ClusterName="team-a", ACLName="private"),
            lambda: team.create_user(UserName="x", AccessString="on", AuthenticationMode={"Type": "iam"}),
            lambda: denied.delete_cluster(ClusterName="team-a"),
        ]
        for call in refused:
            with pytest.raises(ClientError) as e:
                call()
            assert e.value.response["ResponseMetadata"]["HTTPStatusCode"] in (400, 403), e.value
            assert "AccessDenied" in e.value.response["Error"]["Code"], e.value
        team.delete_cluster(ClusterName="team-a")


@pytest.mark.skipif(not REAL, reason="set MCLE_TEST_SIDECARS to run containers")
def test_real_memorydb_cluster():
    running = start({"MCLE_SIDECARS": REAL, "MCLE_SIDECAR_TIMEOUT": "240"})
    try:
        m = client(next(running))
        m.create_user(UserName="app", AccessString="on ~app:* +@all",
                      AuthenticationMode={"Type": "password", "Passwords": [FIRST]})
        m.create_acl(ACLName="mdb-acl", UserNames=["app"])
        cluster = m.create_cluster(ClusterName="one", NodeType="db.t4g.small", ACLName="mdb-acl")["Cluster"]
        app = cluster_client(cluster, username="app", password=FIRST)
        app.set("app:k", "v")
        assert app.get("app:k") == "v"
        with pytest.raises(redis.exceptions.NoPermissionError):
            app.set("other:k", "v")
        m.delete_cluster(ClusterName="one")
        stopped(cluster)
    finally:
        next(running, None)
