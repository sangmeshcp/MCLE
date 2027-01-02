# verifies(L2): aws/rds: CreateDBInstance, DescribeDBInstances, DeleteDBInstance, CreateDBCluster, DescribeDBClusters, DeleteDBCluster
# verifies(L2): azure/sql: Servers_CreateOrUpdate, Servers_Get, Servers_Update, Servers_Delete, Servers_List, Servers_ListByResourceGroup
# verifies(L2): gcp/redis: projects.locations.instances.create, projects.locations.instances.get, projects.locations.instances.list
# verifies(L2): gcp/redis: projects.locations.instances.patch, projects.locations.instances.delete, projects.locations.instances.getAuthString
"""Data planes for managed databases and caches.

External mode points instances at user-supplied servers. Sidecar tests start real containers
and run only when MCLE_TEST_SIDECARS names a container CLI (e.g. docker).
"""
import os
import subprocess
import time

import boto3
import oci
import pymysql
import requests
import pg8000.native
import pytds
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import ResourceControllerV2
import pytest
import redis
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.rdbms.postgresql_flexibleservers import PostgreSQLManagementClient
from azure.mgmt.redis import RedisManagementClient
from azure.mgmt.resource.resources import ResourceManagementClient
from azure.mgmt.sql import SqlManagementClient
from azure.mgmt.sql.models import Database, Server
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import redis_v1

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

from conftest import start

SIDECARS = os.environ.get("MCLE_TEST_SIDECARS")
EXTERNAL = {
    "MCLE_EXTERNAL_REDIS_URL": "redis://:extpw@127.0.0.1:6390",
    "MCLE_EXTERNAL_POSTGRES_URL": "postgres://ext:extpw@127.0.0.1:6543/extdb",
    "MCLE_EXTERNAL_MYSQL_URL": "mysql://root:extpw@127.0.0.1:3307",
    "MCLE_EXTERNAL_SQLSERVER_URL": "sqlserver://sa:extpw@127.0.0.1:14330",
}


@pytest.fixture(scope="module")
def external():
    yield from start(EXTERNAL)


@pytest.fixture(scope="module")
def sidecars():
    if not SIDECARS:
        pytest.skip("set MCLE_TEST_SIDECARS to a container CLI to start real servers")
    yield from start({"MCLE_SIDECARS": SIDECARS})


def containers():
    out = subprocess.run([SIDECARS, "ps", "-q", "--filter", "label=mcle.sidecar=1"],
                         capture_output=True, text=True, check=True).stdout
    return len(out.split())


def until(fn, timeout=30):
    deadline = time.time() + timeout
    while True:
        try:
            return fn()
        except Exception:
            if time.time() > deadline:
                raise
            time.sleep(0.5)


def aws(url, service):
    return boto3.client(service, endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id="AKIAEXAMPLE", aws_secret_access_key="x")


def test_elasticache_external(external):
    ec = aws(external, "elasticache")
    c = ec.create_cache_cluster(CacheClusterId="ext-redis", Engine="redis", NumCacheNodes=1,
                                CacheNodeType="cache.t3.micro")["CacheCluster"]
    got = ec.describe_cache_clusters(CacheClusterId="ext-redis", ShowCacheNodeInfo=True)["CacheClusters"][0]
    assert got["CacheNodes"][0]["Endpoint"] == {"Address": "127.0.0.1", "Port": 6390}
    assert c["CacheClusterId"] == "ext-redis"
    rg = ec.create_replication_group(ReplicationGroupId="ext-rg", ReplicationGroupDescription="d",
                                     Engine="redis", NumCacheClusters=2)["ReplicationGroup"]
    assert rg["NodeGroups"][0]["PrimaryEndpoint"] == {"Address": "127.0.0.1", "Port": 6390}
    member = ec.describe_cache_clusters(CacheClusterId=rg["MemberClusters"][1], ShowCacheNodeInfo=True)
    assert member["CacheClusters"][0]["CacheNodes"][0]["Endpoint"]["Port"] == 6390
    mc = ec.create_cache_cluster(CacheClusterId="ext-mc", Engine="memcached", NumCacheNodes=1,
                                 CacheNodeType="cache.t3.micro")["CacheCluster"]
    assert mc["ConfigurationEndpoint"]["Address"].endswith(".cache.amazonaws.com")


def test_elasticache_sidecar(sidecars):
    ec = aws(sidecars, "elasticache")
    before = containers()
    ec.create_cache_cluster(CacheClusterId="real", Engine="redis", EngineVersion="7.1", NumCacheNodes=1,
                            CacheNodeType="cache.t3.micro", AuthToken="a-long-auth-token-1234",
                            TransitEncryptionEnabled=True)
    node = ec.describe_cache_clusters(CacheClusterId="real", ShowCacheNodeInfo=True)["CacheClusters"][0]
    ep = node["CacheNodes"][0]["Endpoint"]
    r = redis.Redis(host=ep["Address"], port=ep["Port"], password="a-long-auth-token-1234")
    r.set("k", "v")
    assert r.get("k") == b"v"
    with pytest.raises(redis.AuthenticationError):
        redis.Redis(host=ep["Address"], port=ep["Port"], password="wrong").ping()

    sc = ec.create_serverless_cache(ServerlessCacheName="srv", Engine="valkey")["ServerlessCache"]
    assert redis.Redis(host=sc["Endpoint"]["Address"], port=sc["Endpoint"]["Port"]).ping()
    assert containers() == before + 2
    ec.delete_cache_cluster(CacheClusterId="real")
    ec.delete_serverless_cache(ServerlessCacheName="srv")
    assert containers() == before


def test_rds_external(external):
    rds = aws(external, "rds")
    db = rds.create_db_instance(DBInstanceIdentifier="ext-pg", Engine="postgres", DBInstanceClass="db.t3.micro",
                                MasterUsername="app", MasterUserPassword="password1",
                                AllocatedStorage=20)["DBInstance"]
    assert db["Endpoint"]["Address"] == "127.0.0.1" and db["Endpoint"]["Port"] == 6543
    rds.get_waiter("db_instance_available").wait(DBInstanceIdentifier="ext-pg",
                                                 WaiterConfig={"Delay": 1, "MaxAttempts": 3})
    c = rds.create_db_cluster(DBClusterIdentifier="ext-aurora", Engine="aurora-mysql",
                              MasterUsername="admin", MasterUserPassword="password1")["DBCluster"]
    assert (c["Endpoint"], c["Port"]) == ("127.0.0.1", 3307)
    member = rds.create_db_instance(DBInstanceIdentifier="ext-aurora-1", DBClusterIdentifier="ext-aurora",
                                    Engine="aurora-mysql", DBInstanceClass="db.r6g.large")["DBInstance"]
    assert member["Endpoint"]["Port"] == 3307
    got = rds.describe_db_clusters(DBClusterIdentifier="ext-aurora")["DBClusters"][0]
    assert got["DBClusterMembers"][0]["IsClusterWriter"] is True
    rds.delete_db_instance(DBInstanceIdentifier="ext-aurora-1")
    rds.delete_db_cluster(DBClusterIdentifier="ext-aurora", SkipFinalSnapshot=True)
    rds.delete_db_instance(DBInstanceIdentifier="ext-pg", SkipFinalSnapshot=True)
    assert not rds.describe_db_instances()["DBInstances"]


def test_rds_sidecar(sidecars):
    rds = aws(sidecars, "rds")
    before = containers()
    db = rds.create_db_instance(DBInstanceIdentifier="pg", Engine="postgres", EngineVersion="16.4",
                                DBInstanceClass="db.t3.micro", MasterUsername="app",
                                MasterUserPassword="password1", DBName="orders",
                                AllocatedStorage=20)["DBInstance"]
    ep = db["Endpoint"]
    conn = until(lambda: pg8000.native.Connection("app", host=ep["Address"], port=ep["Port"],
                                                  password="password1", database="orders"))
    assert conn.run("select current_database()") == [["orders"]]
    conn.close()
    rds.modify_db_instance(DBInstanceIdentifier="pg", MasterUserPassword="password2", ApplyImmediately=True)
    pg8000.native.Connection("app", host=ep["Address"], port=ep["Port"], password="password2",
                             database="orders").close()
    with pytest.raises(pg8000.exceptions.DatabaseError):
        pg8000.native.Connection("app", host=ep["Address"], port=ep["Port"], password="password1",
                                 database="orders")

    c = rds.create_db_cluster(DBClusterIdentifier="aurora", Engine="aurora-mysql", MasterUsername="admin",
                              MasterUserPassword="password1", DatabaseName="app")["DBCluster"]
    rds.create_db_instance(DBInstanceIdentifier="aurora-1", DBClusterIdentifier="aurora",
                           Engine="aurora-mysql", DBInstanceClass="db.r6g.large")
    conn = until(lambda: pymysql.connect(host=c["Endpoint"], port=c["Port"], user="admin",
                                         password="password1", database="app"))
    with conn.cursor() as cur:
        cur.execute("select database()")
        assert cur.fetchone() == ("app",)
    conn.close()
    assert containers() == before + 2
    rds.delete_db_instance(DBInstanceIdentifier="aurora-1")
    assert containers() == before + 2
    rds.delete_db_cluster(DBClusterIdentifier="aurora", SkipFinalSnapshot=True)
    rds.delete_db_instance(DBInstanceIdentifier="pg", SkipFinalSnapshot=True)
    assert containers() == before


def ibm(url):
    rc = ResourceControllerV2(authenticator=IAMAuthenticator("any-api-key", url=url))
    rc.set_service_url(url)
    return rc


def icd(url, crn, path, method="GET", body=None):
    from urllib.parse import quote
    r = requests.request(method, f"{url}/v5/ibm/deployments/{quote(crn, safe='')}{path}", json=body,
                         headers={"Authorization": "Bearer x", "Host": "api.us-south.databases.cloud.ibm.com"})
    r.raise_for_status()
    return r.json()


def test_ibm_databases_external(external):
    rc = ibm(external)
    inst = rc.create_resource_instance(name="ext-pg", target="us-south", resource_group="rg1",
                                       resource_plan_id="databases-for-postgresql-standard").get_result()
    creds = rc.create_resource_key(name="k", source=inst["id"]).get_result()["credentials"]
    pg = creds["connection"]["postgres"]
    assert pg["hosts"] == [{"hostname": "127.0.0.1", "port": 6543}]
    assert pg["authentication"]["username"] == "ext" and pg["authentication"]["password"] == "extpw"
    assert creds["instance_administration_api"]["deployment_id"] == inst["crn"]
    info = icd(external, inst["crn"], "")
    assert info["deployment"]["type"] == "postgresql"
    rc.delete_resource_instance(id=inst["guid"])


def test_ibm_databases_sidecar(sidecars):
    rc = ibm(sidecars)
    before = containers()
    inst = rc.create_resource_instance(name="pg", target="us-south", resource_group="rg1",
                                       resource_plan_id="databases-for-postgresql-standard",
                                       parameters={"version": "16", "admin_password": "AdminPass1234"}).get_result()
    creds = rc.create_resource_key(name="app", source=inst["id"]).get_result()["credentials"]
    pg = creds["connection"]["postgres"]
    host = pg["hosts"][0]
    conn = until(lambda: pg8000.native.Connection(
        pg["authentication"]["username"], host=host["hostname"], port=host["port"],
        password=pg["authentication"]["password"], database=pg["database"]))
    assert conn.run("select current_database()") == [["ibmclouddb"]]
    conn.close()

    admin = icd(sidecars, inst["crn"], "/users/database/admin/connections/public", "POST",
                {"password": "AdminPass1234"})["connection"]["postgres"]
    conn = pg8000.native.Connection("admin", host=host["hostname"], port=host["port"], password="AdminPass1234",
                                    database="ibmclouddb")
    assert conn.run("select 1") == [[1]]
    conn.close()
    assert admin["composed"][0].startswith("postgres://admin:AdminPass1234@")

    icd(sidecars, inst["crn"], "/users/database", "POST", {"user": {"username": "reporter", "password": "ReportPass12345"}})
    conn = pg8000.native.Connection("reporter", host=host["hostname"], port=host["port"], password="ReportPass12345",
                                    database="ibmclouddb")
    conn.close()

    cache = rc.create_resource_instance(name="cache", target="us-south", resource_group="rg1",
                                        resource_plan_id="databases-for-redis-standard").get_result()
    rd = rc.create_resource_key(name="app", source=cache["id"]).get_result()["credentials"]["connection"]["rediss"]
    r = redis.Redis(host=rd["hosts"][0]["hostname"], port=rd["hosts"][0]["port"],
                    password=rd["authentication"]["password"])
    assert r.ping()
    assert containers() == before + 2
    rc.delete_resource_instance(id=inst["guid"])
    rc.delete_resource_instance(id=cache["guid"])
    assert containers() == before


SUB = "00000000-0000-0000-0000-000000000000"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _Cred:
    def get_token(self, *a, **kw):
        raise AssertionError("unused")


def az(url, cls):
    return cls(_Cred(), SUB, base_url=url, authentication_policy=_Bearer(), polling_interval=0)


def azure_servers(url, rg):
    az(url, ResourceManagementClient).resource_groups.create_or_update(rg, {"location": "eastus"})
    cache = az(url, RedisManagementClient).redis.begin_create(rg, f"{rg}-cache", {
        "location": "eastus", "sku": {"name": "Basic", "family": "C", "capacity": 0},
        "enable_non_ssl_port": True}).result()
    pg = az(url, PostgreSQLManagementClient)
    server = pg.servers.begin_create(rg, f"{rg}-pg", {
        "location": "eastus", "version": "16", "administrator_login": "pgadmin",
        "administrator_login_password": "Pg-pass-123", "sku": {"name": "Standard_B1ms", "tier": "Burstable"},
        "storage": {"storage_size_gb": 32}}).result()
    pg.databases.begin_create(rg, server.name, "orders", {"charset": "UTF8"}).result()
    sql = az(url, SqlManagementClient)
    sql_server = sql.servers.begin_create_or_update(rg, f"{rg}-sql", Server(
        location="eastus", administrator_login="sqladmin",
        administrator_login_password="Sql-pass-123")).result()
    return cache, server, sql_server


def test_azure_external(external):
    cache, server, sql_server = azure_servers(external, "ext")
    assert (cache.host_name, cache.port, cache.ssl_port) == ("127.0.0.1", 6390, 6390)
    assert server.fully_qualified_domain_name == "127.0.0.1"
    assert sql_server.fully_qualified_domain_name == "127.0.0.1"
    assert sql_server.administrator_login_password is None
    sql = az(external, SqlManagementClient)
    assert [s.name for s in sql.servers.list_by_resource_group("ext")] == ["ext-sql"]
    assert "ext-sql" in [s.name for s in sql.servers.list()]
    sql.servers.begin_update("ext", "ext-sql", {"tags": {"env": "test"}}).result()
    assert sql.servers.get("ext", "ext-sql").tags == {"env": "test"}


def test_azure_sidecar(sidecars):
    with_sql = "sqlserver" in os.environ.get("MCLE_TEST_SIDECAR_ENGINES", "sqlserver")
    before = containers()
    cache, server, _ = azure_servers(sidecars, "real")
    key = az(sidecars, RedisManagementClient).redis.list_keys("real", cache.name).primary_key
    r = redis.Redis(host=cache.host_name, port=cache.port, password=key)
    assert r.ping()
    con = until(lambda: pg8000.native.Connection("pgadmin", host=server.fully_qualified_domain_name,
                                                 port=5432, password="Pg-pass-123", database="orders"))
    assert con.run("SELECT current_database()") == [["orders"]]
    con.close()
    if with_sql:
        sql = az(sidecars, SqlManagementClient)
        sql.databases.begin_create_or_update("real", "real-sql", "app", Database(location="eastus")).result()
        host = sql.servers.get("real", "real-sql").fully_qualified_domain_name
        with pytds.connect(host, database="app", user="sqladmin", password="Sql-pass-123", port=1433) as c:
            with c.cursor() as cur:
                cur.execute("SELECT DB_NAME()")
                assert cur.fetchone()[0] == "app"
    az(sidecars, RedisManagementClient).redis.begin_delete("real", cache.name).result()
    az(sidecars, PostgreSQLManagementClient).servers.begin_delete("real", server.name).result()
    az(sidecars, SqlManagementClient).servers.begin_delete("real", "real-sql").result()
    assert containers() == before


def memorystore(url):
    return redis_v1.CloudRedisClient(transport="rest", credentials=AnonymousCredentials(),
                                     client_options=ClientOptions(api_endpoint=url))


def cloud_sql(url, project, body):
    base = f"{url}/sql/v1beta4/projects/{project}/instances"
    h = {"Authorization": "Bearer x"}
    requests.post(base, json=body, headers=h).raise_for_status()
    return base, h


def test_gcp_external(external):
    ms = memorystore(external)
    parent = "projects/p1/locations/us-central1"
    inst = ms.create_instance(parent=parent, instance_id="cache", instance={
        "tier": redis_v1.Instance.Tier.BASIC, "memory_size_gb": 1, "auth_enabled": True}).result()
    assert (inst.host, inst.port) == ("127.0.0.1", 6390)
    assert ms.get_instance(name=inst.name).host == "127.0.0.1"
    assert len(ms.get_instance_auth_string(name=inst.name).auth_string) == 32
    assert [i.name for i in ms.list_instances(parent=parent)] == [inst.name]
    ms.update_instance(update_mask={"paths": ["display_name"]},
                       instance={"name": inst.name, "display_name": "c"}).result()
    ms.delete_instance(name=inst.name).result()

    base, h = cloud_sql(external, "p1", {"name": "pg", "databaseVersion": "POSTGRES_16", "rootPassword": "x"})
    assert requests.get(f"{base}/pg", headers=h).json()["ipAddresses"][0]["ipAddress"] == "127.0.0.1"


def test_gcp_sidecar(sidecars):
    before = containers()
    ms = memorystore(sidecars)
    inst = ms.create_instance(parent="projects/p1/locations/us-central1", instance_id="cache", instance={
        "tier": redis_v1.Instance.Tier.BASIC, "memory_size_gb": 1, "auth_enabled": True,
        "redis_version": "REDIS_6_X"}).result()
    auth = ms.get_instance_auth_string(name=inst.name).auth_string
    r = redis.Redis(host=inst.host, port=inst.port, password=auth)
    assert r.info()["redis_version"].startswith("6.")

    base, h = cloud_sql(sidecars, "p1", {"name": "my", "databaseVersion": "MYSQL_8_0", "rootPassword": "root-pw"})
    requests.post(f"{base}/my/databases", json={"name": "shop"}, headers=h).raise_for_status()
    requests.post(f"{base}/my/users", json={"name": "app", "password": "app-pw"}, headers=h).raise_for_status()
    ip = requests.get(f"{base}/my", headers=h).json()["ipAddresses"][0]["ipAddress"]
    con = until(lambda: pymysql.connect(host=ip, port=3306, user="app", password="app-pw", database="shop"))
    with con.cursor() as cur:
        cur.execute("SELECT DATABASE()")
        assert cur.fetchone() == ("shop",)
    con.close()
    requests.put(f"{base}/my/users", params={"name": "app"}, json={"name": "app", "password": "new-pw"},
                 headers=h).raise_for_status()
    pymysql.connect(host=ip, port=3306, user="app", password="new-pw").close()

    ms.delete_instance(name=inst.name).result()
    requests.delete(f"{base}/my", headers=h).raise_for_status()
    assert containers() == before


def oci_clients(url, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    fp = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
    cfg = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
           "fingerprint": fp, "key_file": str(key_file)}
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], fp, str(key_file))
    return (oci.core.VirtualNetworkClient(cfg, signer=signer, service_endpoint=url),
            oci.mysql.DbSystemClient(cfg, signer=signer, service_endpoint=url))


def oci_mysql(url, tmp_path):
    net, db = oci_clients(url, tmp_path)
    comp = "ocid1.compartment.oc1..db"
    vcn = net.create_vcn(oci.core.models.CreateVcnDetails(compartment_id=comp, cidr_block="10.0.0.0/16")).data
    subnet = net.create_subnet(oci.core.models.CreateSubnetDetails(
        compartment_id=comp, vcn_id=vcn.id, cidr_block="10.0.1.0/24")).data
    sysdb = db.create_db_system(oci.mysql.models.CreateDbSystemDetails(
        compartment_id=comp, shape_name="MySQL.2", subnet_id=subnet.id, admin_username="admin",
        admin_password="Admin-pw-123", availability_domain="AD-1")).data
    return db, sysdb


def test_oci_external(external, tmp_path):
    db, sysdb = oci_mysql(external, tmp_path)
    got = db.get_db_system(sysdb.id).data
    assert (got.ip_address, got.port, got.endpoints[0].port) == ("127.0.0.1", 3307, 3307)


def test_oci_sidecar(sidecars, tmp_path):
    before = containers()
    db, sysdb = oci_mysql(sidecars, tmp_path)
    assert db.get_db_system(sysdb.id).data.ip_address == sysdb.ip_address == "127.0.0.1"
    con = until(lambda: pymysql.connect(host=sysdb.ip_address, port=sysdb.port, user="admin",
                                        password="Admin-pw-123"))
    con.close()
    db.delete_db_system(sysdb.id)
    assert containers() == before
