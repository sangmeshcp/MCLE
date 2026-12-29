# verifies(L2): azure/mysql: Servers_Create, Servers_Get, Servers_Update, Servers_Delete, Servers_List, Servers_ListByResourceGroup
# verifies(L2): azure/mysql: Servers_Start, Servers_Stop, Servers_Restart
# verifies(L2): azure/mysql: Databases_CreateOrUpdate, Databases_Get, Databases_Delete, Databases_ListByServer
# verifies(L2): azure/mysql: FirewallRules_CreateOrUpdate, FirewallRules_Get, FirewallRules_Delete, FirewallRules_ListByServer
# verifies(L2): azure/mysql: Configurations_CreateOrUpdate, Configurations_Get, Configurations_Update, Configurations_ListByServer
# verifies(L2): azure/mysql: CheckNameAvailability_Execute, CheckNameAvailabilityWithoutLocation_Execute
"""Azure Database for MySQL flexible servers with the management SDK. The container tests use a
stand-in that answers as MySQL greets; `real_` tests need a container engine and run only where
MCLE_TEST_SIDECARS names its CLI (the `sidecars` CI job)."""

import base64
import json
import os
import socketserver
import sys
import threading
import urllib.request
import uuid

import pymysql
import pytest
import requests
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.identity import ClientSecretCredential
from azure.mgmt.authorization import AuthorizationManagementClient
from azure.mgmt.rdbms.mysql_flexibleservers import MySQLManagementClient
from azure.mgmt.rdbms.mysql_flexibleservers.models import Configuration, Database, FirewallRule, Server
from azure.mgmt.resource.resources import ResourceManagementClient
from conftest import start

REAL = os.environ.get("MCLE_TEST_SIDECARS")
SUB = "00000000-0000-0000-0000-000000000000"
RG = "rg-mysql"
PASSWORD = "Sup3r-secret-pw"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


def clients(url):
    kw = dict(base_url=url, authentication_policy=_Bearer(), retry_total=0)
    ResourceManagementClient(_UnusedCredential(), SUB, **kw).resource_groups.create_or_update(RG, {"location": "eastus"})
    return MySQLManagementClient(_UnusedCredential(), SUB, **kw)


def server(version="8.0.21"):
    return Server(location="eastus", administrator_login="adm", administrator_login_password=PASSWORD,
                  version=version)


def test_server_lifecycle(mcle):
    db = clients(mcle)
    assert db.check_name_availability.execute("eastus", {"name": "my1", "type": "x"}).name_available
    created = db.servers.begin_create(RG, "my1", server()).result()
    assert created.version == "8.0.21" and created.state == "Ready"
    assert created.fully_qualified_domain_name == "my1.mysql.database.azure.com"
    assert created.administrator_login_password is None
    # The floor version of the SDK has only the regional check.
    if hasattr(db, "check_name_availability_without_location"):
        assert not db.check_name_availability_without_location.execute({"name": "my1", "type": "x"}).name_available
    assert not db.check_name_availability.execute("eastus", {"name": "my1", "type": "x"}).name_available
    assert [s.name for s in db.servers.list_by_resource_group(RG)] == ["my1"]
    assert "my1" in [s.name for s in db.servers.list()]
    db.servers.begin_update(RG, "my1", {"tags": {"env": "t"}}).result()
    assert db.servers.get(RG, "my1").tags == {"env": "t"}

    db.databases.begin_create_or_update(RG, "my1", "app", Database()).result()
    assert db.databases.get(RG, "my1", "app").charset == "utf8mb4"
    assert [d.name for d in db.databases.list_by_server(RG, "my1")] == ["app"]
    db.databases.begin_delete(RG, "my1", "app").result()
    with pytest.raises(ResourceNotFoundError):
        db.databases.get(RG, "my1", "app")

    rule = FirewallRule(start_ip_address="10.0.0.1", end_ip_address="10.0.0.9")
    db.firewall_rules.begin_create_or_update(RG, "my1", "office", rule).result()
    assert db.firewall_rules.get(RG, "my1", "office").end_ip_address == "10.0.0.9"
    assert [r.name for r in db.firewall_rules.list_by_server(RG, "my1")] == ["office"]
    with pytest.raises(HttpResponseError) as e:
        db.firewall_rules.begin_create_or_update(
            RG, "my1", "bad", FirewallRule(start_ip_address="10.0.0.9", end_ip_address="10.0.0.1")).result()
    assert e.value.status_code == 400
    db.firewall_rules.begin_delete(RG, "my1", "office").result()
    with pytest.raises(ResourceNotFoundError):
        db.firewall_rules.get(RG, "my1", "office")

    assert db.configurations.get(RG, "my1", "max_connections").source == "system-default"
    db.configurations.begin_update(RG, "my1", "max_connections", Configuration(value="200")).result()
    assert db.configurations.get(RG, "my1", "max_connections").value == "200"
    assert [c.name for c in db.configurations.list_by_server(RG, "my1")] == ["max_connections"]
    # The 2021-05-01 SDK has no create-or-update for a parameter.
    put = requests.put(f"{mcle}/subscriptions/{SUB}/resourceGroups/{RG}/providers/Microsoft.DBforMySQL/"
                       "flexibleServers/my1/configurations/wait_timeout?api-version=2024-12-30",
                       json={"properties": {"value": "9", "source": "user-override"}},
                       headers={"Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."})
    assert put.status_code < 300, put.text
    assert db.configurations.get(RG, "my1", "wait_timeout").value == "9"

    with pytest.raises(HttpResponseError) as e:
        db.servers.begin_start(RG, "my1").result()
    assert e.value.status_code == 409
    db.servers.begin_stop(RG, "my1").result()
    assert db.servers.get(RG, "my1").state == "Stopped"
    db.servers.begin_start(RG, "my1").result()
    assert db.servers.get(RG, "my1").state == "Ready"
    db.servers.begin_restart(RG, "my1", {}).result()
    db.servers.begin_delete(RG, "my1").result()
    with pytest.raises(ResourceNotFoundError):
        db.servers.get(RG, "my1")
    with pytest.raises(ResourceNotFoundError):
        db.firewall_rules.get(RG, "my1", "office")


class Greets(socketserver.BaseRequestHandler):
    def handle(self):
        self.request.sendall(b"\x4a\x00\x00\x00\x0a8.0.0\x00")


@pytest.mark.skipif(sys.platform != "linux", reason="each server has a loopback address of its own")
def test_a_container_per_server_follows_its_state(tmp_path):
    fake = socketserver.ThreadingTCPServer(("0.0.0.0", 0), Greets)
    fake.daemon_threads = True
    threading.Thread(target=fake.serve_forever, daemon=True).start()
    # `sent` holds what the client read from standard input: no statement is an argument.
    calls, sent = tmp_path / "calls", tmp_path / "sent"
    cli = tmp_path / "docker"
    cli.write_text(f'#!/bin/sh\necho "$@ PWD_SET=${{MYSQL_PWD:+yes}}" >> {calls}\ncase "$1" in\n'
                   f'  run) echo c0ffee ;;\n  port) echo 127.0.0.1:{fake.server_address[1]} ;;\n'
                   f'  inspect) echo true ;;\n  exec) cat >> {sent} ;;\nesac\n')
    cli.chmod(0o755)

    def ran(verb):
        return [c for c in calls.read_text().splitlines() if c.startswith(verb + " ")]

    def removed(count):
        import time
        deadline = time.time() + 10
        while sum(c.split().count("c0ffee") for c in ran("rm")) < count:
            assert time.time() < deadline, calls.read_text()
            time.sleep(0.1)

    running = start({"MCLE_SIDECARS": str(cli), "MCLE_SIDECAR_TIMEOUT": "20"})
    try:
        url = next(running)
        db = clients(url)
        # The stand-in's port mapping names the fake; the probe reaches it on the server's address.
        created = db.servers.begin_create(RG, "one", server("8.4")).result()
        assert created.fully_qualified_domain_name.startswith("127.0.0."), created
        (run,) = ran("run")
        assert ":3306:3306" in run and "mysql:8.4" in run and "--env-file=" in run
        db.databases.begin_create_or_update(RG, "one", "app", Database()).result()
        db.databases.begin_delete(RG, "one", "app").result()
        statements = ran("exec")
        assert "CREATE DATABASE IF NOT EXISTS `app`" in sent.read_text()
        assert "DROP DATABASE IF EXISTS `app`" in sent.read_text()
        assert not any("DATABASE" in c for c in statements), statements
        assert all("PWD_SET=yes" in c for c in statements), statements
        assert PASSWORD not in calls.read_text()

        db.servers.begin_stop(RG, "one").result()
        assert ran("stop") and not ran("rm")
        db.databases.list_by_server(RG, "one")
        for action in ("start", "restart"):
            args = (RG, "one", {}) if action == "restart" else (RG, "one")
            getattr(db.servers, f"begin_{action}")(*args).result()
            assert ran(action), calls.read_text()
        # A state snapshot holds no password: setting it again gives the server a container
        # with its databases.
        db.databases.begin_create_or_update(RG, "one", "kept", Database()).result()
        state = requests.get(f"{url}/_mcle/state/export")
        state.raise_for_status()
        requests.post(f"{url}/_mcle/reset").raise_for_status()
        removed(1)
        requests.post(f"{url}/_mcle/state/import", data=state.content).raise_for_status()
        calls.write_text("")
        sent.write_text("")
        db.servers.begin_update(RG, "one", {"tags": {"a": "b"}}).result()
        assert not ran("run"), calls.read_text()
        db.servers.begin_update(RG, "one", {"administrator_login_password": PASSWORD}).result()
        assert ran("run") and "CREATE DATABASE IF NOT EXISTS `kept`" in sent.read_text()
        db.servers.begin_delete(RG, "one").result()
        removed(1)
        db.servers.begin_create(RG, "two", server()).result()
        requests.post(f"{url}/_mcle/reset").raise_for_status()
        removed(2)
    finally:
        next(running, None)
        fake.shutdown()


@pytest.mark.skipif(sys.platform == "win32", reason="the stand-in CLI is a shell script")
def test_a_server_that_does_not_start_leaves_nothing(tmp_path):
    calls = tmp_path / "calls"
    cli = tmp_path / "docker"
    # Its container exits at once.
    cli.write_text(f'#!/bin/sh\necho "$@" >> {calls}\ncase "$1" in\n  run) echo c0ffee ;;\n'
                   f'  port) echo 127.0.0.1:9 ;;\n  inspect) echo false ;;\nesac\n')
    cli.chmod(0o755)
    running = start({"MCLE_SIDECARS": str(cli), "MCLE_SIDECAR_TIMEOUT": "10"})
    try:
        db = clients(next(running))
        with pytest.raises(HttpResponseError) as e:
            db.servers.begin_create(RG, "broken", server()).result()
        assert "exited" in e.value.message and PASSWORD not in e.value.message
        with pytest.raises(ResourceNotFoundError):
            db.servers.get(RG, "broken")
        assert any(c.startswith("rm ") and "c0ffee" in c for c in calls.read_text().splitlines())
    finally:
        next(running, None)


ARM = "https://management.azure.com/.default"


def test_mysql_permissions_under_enforce(tmp_path, monkeypatch):
    for url in start():
        bundle = tmp_path / "ca.pem"
        bundle.write_bytes(urllib.request.urlopen(f"{url}/_mcle/ca.pem").read())
        monkeypatch.setenv("REQUESTS_CA_BUNDLE", str(bundle))
        https = url.replace("http://", "https://")

        def identity(app):
            cred = ClientSecretCredential("11111111-1111-1111-1111-111111111111", app, "secret",
                                          authority=https, disable_instance_discovery=True)
            claims = cred.get_token(ARM).token.split(".")[1]
            oid = json.loads(base64.urlsafe_b64decode(claims + "=" * (-len(claims) % 4)))["oid"]
            return cred, oid

        def of(client, cred):
            return client(cred, SUB, base_url=https, credential_scopes=[ARM], retry_total=0)

        admin, admin_oid = identity("admin-app")
        user, user_oid = identity("mysql-app")
        of(ResourceManagementClient, admin).resource_groups.create_or_update(RG, {"location": "eastus"})
        managed = of(MySQLManagementClient, admin)
        for name in ("mine", "theirs"):
            managed.servers.begin_create(RG, name, server()).result()
        auth = of(AuthorizationManagementClient, admin)
        scope = f"/subscriptions/{SUB}/resourceGroups/{RG}/providers/Microsoft.DBforMySQL/flexibleServers/mine"

        def grant(role, at, oid):
            found = next(iter(auth.role_definitions.list(at, filter=f"roleName eq '{role}'")))
            auth.role_assignments.create(at, str(uuid.uuid4()), {"role_definition_id": found.id, "principal_id": oid})

        grant("Owner", f"/subscriptions/{SUB}", admin_oid)
        grant("Contributor", scope, user_oid)
        deny = requests.put(
            f"{https}{scope}/providers/Microsoft.Authorization/denyAssignments/{uuid.uuid4()}",
            params={"api-version": "2022-04-01"}, verify=str(bundle),
            headers={"Authorization": f"Bearer {admin.get_token(ARM).token}"},
            json={"properties": {
                "denyAssignmentName": "keep-servers",
                "permissions": [{"actions": ["Microsoft.DBforMySQL/flexibleServers/delete"]}],
                "principals": [{"id": "00000000-0000-0000-0000-000000000000", "type": "SystemDefined"}],
                "excludePrincipals": [{"id": admin_oid, "type": "ServicePrincipal"}]}})
        assert deny.status_code == 201, deny.text
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"}).raise_for_status()

        mine = of(MySQLManagementClient, user)
        assert mine.servers.get(RG, "mine").name == "mine"
        mine.databases.begin_create_or_update(RG, "mine", "app", Database()).result()
        for refused, code in [
            (lambda: mine.servers.get(RG, "theirs"), "AuthorizationFailed"),
            (lambda: mine.databases.begin_create_or_update(RG, "theirs", "app", Database()).result(),
             "AuthorizationFailed"),
            (lambda: mine.servers.begin_stop(RG, "theirs").result(), "AuthorizationFailed"),
            (lambda: mine.servers.begin_delete(RG, "mine").result(), "DenyAssignmentAuthorizationFailed"),
        ]:
            with pytest.raises(HttpResponseError) as e:
                refused()
            assert e.value.status_code == 403 and e.value.error.code == code, e.value


@pytest.mark.skipif(not REAL, reason="set MCLE_TEST_SIDECARS to run containers")
def test_real_mysql_flexible_server():
    running = start({"MCLE_SIDECARS": REAL, "MCLE_SIDECAR_TIMEOUT": "300"})
    try:
        db = clients(next(running))
        created = db.servers.begin_create(RG, "real", server("8.4")).result()
        host = created.fully_qualified_domain_name

        def databases():
            connection = pymysql.connect(host=host, port=3306, user="adm", password=PASSWORD, connect_timeout=10)
            with connection, connection.cursor() as cursor:
                cursor.execute("SHOW DATABASES")
                return {row[0] for row in cursor.fetchall()}

        db.databases.begin_create_or_update(RG, "real", "app", Database()).result()
        assert "app" in databases()
        db.servers.begin_stop(RG, "real").result()
        with pytest.raises(pymysql.err.OperationalError):
            databases()
        db.servers.begin_start(RG, "real").result()
        assert "app" in databases()
        db.databases.begin_delete(RG, "real", "app").result()
        assert "app" not in databases()
        db.servers.begin_delete(RG, "real").result()
    finally:
        next(running, None)
