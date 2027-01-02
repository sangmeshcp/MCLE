# verifies(L2): aws/mq: CreateBroker, DescribeBroker, ListBrokers, UpdateBroker, RebootBroker, DeleteBroker
# verifies(L2): aws/mq: CreateUser, DescribeUser, UpdateUser, DeleteUser, ListUsers, CreateTags, DeleteTags, ListTags
# verifies(L2): aws/mq: CreateConfiguration, DescribeConfiguration, UpdateConfiguration, DeleteConfiguration
# verifies(L2): aws/mq: ListConfigurations, DescribeConfigurationRevision, ListConfigurationRevisions
# verifies(L2): aws/mq: DescribeBrokerEngineTypes, DescribeBrokerInstanceOptions, DescribeSharedResources
"""Amazon MQ with boto3. The server tests use a stand-in container CLI; `real_` tests need a
container engine and run only where MCLE_TEST_SIDECARS names its CLI (the `sidecars` CI job)."""

import base64
import socket
import sys
from urllib.parse import urlsplit

import boto3
import pytest
import requests
from botocore.config import Config
from botocore.exceptions import ClientError
from conftest import start
from engine_fake import Cli
from engine_real import REAL, eventually, server as real_server

PASSWORD, SECOND = "a-long-password-1", "another-password-2"


def client(url):
    return boto3.client("mq", endpoint_url=url, region_name="us-east-1", aws_access_key_id="test",
                        aws_secret_access_key="test",
                        config=Config(retries={"max_attempts": 1}, read_timeout=120))


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def broker(mq, name, engine="ACTIVEMQ", **kwargs):
    return mq.create_broker(BrokerName=name, EngineType=engine, DeploymentMode="SINGLE_INSTANCE",
                            HostInstanceType="mq.t3.micro", PubliclyAccessible=False,
                            Users=[{"Username": "admin", "Password": PASSWORD, "ConsoleAccess": True}],
                            **kwargs)


def test_broker_lifecycle_users_and_tags(mcle):
    mq = client(mcle)
    made = broker(mq, "orders", Tags={"team": "a"}, CreatorRequestId="once")
    bid, arn = made["BrokerId"], made["BrokerArn"]
    assert broker(mq, "orders", CreatorRequestId="once")["BrokerId"] == bid
    assert code(broker, mq=mq, name="orders") == "ConflictException"

    found = mq.describe_broker(BrokerId=bid)
    assert found["BrokerState"] == "RUNNING" and found["EngineVersion"] == "5.19"
    assert found["Users"] == [{"Username": "admin"}]
    assert found["BrokerInstances"][0]["Endpoints"][0].startswith(f"ssl://{bid}-1.mq.")
    current = found["Configurations"]["Current"]
    assert current["Revision"] == 1
    assert mq.describe_configuration(ConfigurationId=current["Id"])["EngineType"] == "ACTIVEMQ"
    assert [b["BrokerId"] for b in mq.list_brokers()["BrokerSummaries"]] == [bid]

    mq.create_user(BrokerId=bid, Username="app", Password=PASSWORD, Groups=["writers"])
    assert mq.describe_user(BrokerId=bid, Username="app")["Pending"]["PendingChange"] == "CREATE"
    assert code(mq.create_user, BrokerId=bid, Username="app", Password=PASSWORD) == "ConflictException"
    mq.update_broker(BrokerId=bid, HostInstanceType="mq.m5.large")
    assert mq.describe_broker(BrokerId=bid)["PendingHostInstanceType"] == "mq.m5.large"
    mq.reboot_broker(BrokerId=bid)
    assert mq.describe_broker(BrokerId=bid)["HostInstanceType"] == "mq.m5.large"
    assert "Pending" not in mq.describe_user(BrokerId=bid, Username="app")

    mq.update_user(BrokerId=bid, Username="app", Groups=["readers"])
    user = mq.describe_user(BrokerId=bid, Username="app")
    assert user["Groups"] == ["writers"] and user["Pending"]["Groups"] == ["readers"]
    mq.delete_user(BrokerId=bid, Username="admin")
    assert {u["Username"]: u.get("PendingChange") for u in mq.list_users(BrokerId=bid)["Users"]} == {
        "admin": "DELETE", "app": "UPDATE"}
    mq.reboot_broker(BrokerId=bid)
    assert [u["Username"] for u in mq.list_users(BrokerId=bid)["Users"]] == ["app"]
    assert code(mq.describe_user, BrokerId=bid, Username="admin") == "NotFoundException"

    mq.create_tags(ResourceArn=arn, Tags={"env": "test"})
    assert mq.list_tags(ResourceArn=arn)["Tags"] == {"team": "a", "env": "test"}
    mq.delete_tags(ResourceArn=arn, TagKeys=["team"])
    assert mq.list_tags(ResourceArn=arn)["Tags"] == {"env": "test"}

    assert mq.delete_broker(BrokerId=bid)["BrokerId"] == bid
    assert code(mq.describe_broker, BrokerId=bid) == "NotFoundException"
    assert mq.list_configurations()["Configurations"] == []


def test_configurations_and_their_revisions(mcle):
    mq = client(mcle)
    made = mq.create_configuration(Name="tuned", EngineType="ACTIVEMQ", EngineVersion="5.18")
    cid = made["Id"]
    assert made["LatestRevision"]["Revision"] == 1
    assert code(mq.create_configuration, Name="tuned", EngineType="ACTIVEMQ") == "ConflictException"
    data = base64.b64encode(b'<broker schedulePeriodForDestinationPurge="10000"/>').decode()
    new = mq.update_configuration(ConfigurationId=cid, Data=data, Description="purge")
    assert new["LatestRevision"]["Revision"] == 2
    assert mq.describe_configuration_revision(ConfigurationId=cid, ConfigurationRevision="2")["Data"] == data
    revisions = mq.list_configuration_revisions(ConfigurationId=cid)["Revisions"]
    assert [r["Revision"] for r in revisions] == [1, 2]
    assert code(mq.update_configuration, ConfigurationId=cid, Data="not base64!") == "BadRequestException"

    bid = broker(mq, "configured", Configuration={"Id": cid, "Revision": 2})["BrokerId"]
    assert mq.describe_broker(BrokerId=bid)["Configurations"]["Current"] == {"Id": cid, "Revision": 2}
    assert code(mq.delete_configuration, ConfigurationId=cid) == "ConflictException"
    mq.delete_broker(BrokerId=bid)
    mq.delete_configuration(ConfigurationId=cid)
    assert code(mq.describe_configuration, ConfigurationId=cid) == "NotFoundException"


def test_catalogue_and_refusals(mcle):
    mq = client(mcle)
    engines = mq.describe_broker_engine_types(EngineType="RABBITMQ")["BrokerEngineTypes"]
    assert [v["Name"] for v in engines[0]["EngineVersions"]] == ["3.13", "4.2"]
    options = mq.describe_broker_instance_options(EngineType="ACTIVEMQ", HostInstanceType="mq.m5.large")
    assert {o["StorageType"] for o in options["BrokerInstanceOptions"]} == {"EBS", "EFS"}
    page = mq.describe_broker_instance_options(MaxResults=5)
    assert len(page["BrokerInstanceOptions"]) == 5 and page["NextToken"]

    user = [{"Username": "admin", "Password": PASSWORD}]
    base = {"BrokerName": "no", "EngineType": "RABBITMQ", "DeploymentMode": "SINGLE_INSTANCE",
            "HostInstanceType": "mq.t3.micro", "PubliclyAccessible": False, "Users": user}
    for change in ({"Users": [{"Username": "a-user", "Password": "short"}]}, {"Users": user * 2},
                   {"EngineVersion": "3.8"}, {"DeploymentMode": "ACTIVE_STANDBY_MULTI_AZ"},
                   {"AuthenticationStrategy": "LDAP"}, {"HostInstanceType": "mq.huge"}):
        assert code(mq.create_broker, **{**base, **change}) == "BadRequestException", change
    rabbit = mq.create_broker(**base)["BrokerId"]
    found = mq.describe_broker(BrokerId=rabbit)
    assert "Users" not in found and found["BrokerInstances"][0]["Endpoints"][0].startswith("amqps://")
    assert code(mq.list_users, BrokerId=rabbit) == "BadRequestException"
    if hasattr(mq, "describe_shared_resources"):  # not in the oldest supported boto3
        assert mq.describe_shared_resources(BrokerId=rabbit)["SharedResources"] == []
    assert found["EngineType"] == "RABBITMQ"
    mq.delete_broker(BrokerId=rabbit)


def greets(endpoint, send=b""):
    url = urlsplit(endpoint)
    with socket.create_connection((url.hostname, url.port), timeout=5) as s:
        if send:
            s.sendall(send)
        return s.recv(64)


@pytest.mark.skipif(sys.platform == "win32", reason="the stand-in is a script")
def test_brokers_run_in_containers_with_sidecars(tmp_path):
    cli = Cli(tmp_path)
    server = start({"MCLE_SIDECARS": str(cli.path), "MCLE_SIDECAR_TIMEOUT": "20"})
    mq = client(next(server))
    try:
        active = broker(mq, "live")["BrokerId"]
        run = cli.entries("run")[-1]
        assert run["run"] == "apache/activemq:5.19.13"
        endpoints = mq.describe_broker(BrokerId=active)["BrokerInstances"][0]["Endpoints"]
        assert [e.split(":")[0] for e in endpoints] == ["tcp", "amqp", "stomp", "mqtt", "ws"]
        assert b"ActiveMQ" in greets(endpoints[0])
        script = cli.entries("stdin")[-1]["stdin"]
        assert f'username="admin" password="{PASSWORD}"' in script
        assert not any(PASSWORD in line for line in cli.commands())
        assert cli.commands("restart ")

        mq.create_user(BrokerId=active, Username="late", Password=SECOND)
        assert "late" not in cli.entries("stdin")[-1]["stdin"]
        mq.reboot_broker(BrokerId=active)
        assert 'username="late"' in cli.entries("stdin")[-1]["stdin"]
        assert mq.describe_broker(BrokerId=active)["BrokerInstances"][0]["Endpoints"] == endpoints

        rabbit = broker(mq, "bunny", "RABBITMQ", EngineVersion="4.2")["BrokerId"]
        run = cli.entries("run")[-1]
        assert run["run"] == "rabbitmq:4.2-management-alpine"
        assert run["env"]["RABBITMQ_DEFAULT_USER"] == "admin"
        assert run["env"]["RABBITMQ_DEFAULT_PASS"] == PASSWORD
        found = mq.describe_broker(BrokerId=rabbit)["BrokerInstances"][0]
        assert greets(found["Endpoints"][0], b"AMQP\0\0\x09\x01")[:1] == b"\x01"
        assert found["ConsoleURL"].startswith("http://127.0.0.1:")

        data = base64.b64encode(b"<broker><x/></broker>").decode()
        cfg = mq.create_configuration(Name="custom", EngineType="ACTIVEMQ")["Id"]
        mq.update_configuration(ConfigurationId=cfg, Data=data)
        assert code(mq.update_broker, BrokerId=active, Configuration={"Id": cfg}) == "BadRequestException"

        for bid in (active, rabbit):
            mq.delete_broker(BrokerId=bid)
        assert cli.removed() >= {e["id"] for e in cli.entries("run")}
    finally:
        next(server, None)


def stomp(endpoint, user, password):
    """A STOMP connection: returns the socket and a function that reads one frame."""
    url = urlsplit(endpoint)
    s = socket.create_connection((url.hostname, url.port), timeout=15)
    buffered = bytearray()

    def frame():
        while b"\0" not in buffered:
            got = s.recv(4096)
            assert got, f"the broker closed the connection: {bytes(buffered)!r}"
            buffered.extend(got)
        end = buffered.index(0)
        text = bytes(buffered[:end]).lstrip(b"\r\n").decode()
        del buffered[: end + 1]
        return text

    s.sendall(f"CONNECT\naccept-version:1.2\nhost:/\nlogin:{user}\npasscode:{password}\n\n\0".encode())
    return s, frame


def round_trip(endpoint, user, password, body):
    s, frame = stomp(endpoint, user, password)
    with s:
        assert frame().startswith("CONNECTED")
        s.sendall(b"SUBSCRIBE\nid:0\ndestination:/queue/orders\n\n\0")
        s.sendall(f"SEND\ndestination:/queue/orders\n\n{body}\0".encode())
        got = frame()
        assert got.startswith("MESSAGE") and got.endswith(body), got


def refused(endpoint, user, password):
    s, frame = stomp(endpoint, user, password)
    with s:
        assert frame().startswith("ERROR")


@pytest.mark.skipif(not REAL, reason="set MCLE_TEST_SIDECARS to run containers")
def test_real_activemq_broker():
    for url in real_server():
        mq = client(url)
        bid = broker(mq, "real-active")["BrokerId"]
        endpoints = mq.describe_broker(BrokerId=bid)["BrokerInstances"][0]["Endpoints"]
        at = next(e for e in endpoints if e.startswith("stomp://"))
        eventually(lambda: round_trip(at, "admin", PASSWORD, "first"))
        refused(at, "admin", "not-the-password")

        mq.create_user(BrokerId=bid, Username="late", Password=SECOND)
        mq.reboot_broker(BrokerId=bid)
        eventually(lambda: round_trip(at, "late", SECOND, "second"))
        mq.delete_broker(BrokerId=bid)


@pytest.mark.skipif(not REAL, reason="set MCLE_TEST_SIDECARS to run containers")
def test_real_rabbitmq_broker():
    for url in real_server():
        mq = client(url)
        bid = broker(mq, "real-rabbit", "RABBITMQ", EngineVersion="4.2")["BrokerId"]
        api = mq.describe_broker(BrokerId=bid)["BrokerInstances"][0]["ConsoleURL"].rstrip("/") + "/api"

        def post(method, path, body):
            response = requests.request(method, api + path, json=body, auth=("admin", PASSWORD), timeout=15)
            response.raise_for_status()
            return response

        eventually(lambda: post("PUT", "/queues/%2F/orders", {"durable": True}))
        sent = post("POST", "/exchanges/%2F/amq.default/publish", {
            "routing_key": "orders", "payload": "hello", "payload_encoding": "string", "properties": {}})
        assert sent.json()["routed"] is True
        got = post("POST", "/queues/%2F/orders/get",
                   {"count": 1, "ackmode": "ack_requeue_false", "encoding": "auto"})
        assert got.json()[0]["payload"] == "hello"
        mq.delete_broker(BrokerId=bid)
