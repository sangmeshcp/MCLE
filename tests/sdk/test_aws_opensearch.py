# verifies(L2): aws/opensearch: CreateDomain, DescribeDomain, DescribeDomains, DescribeDomainConfig, UpdateDomainConfig, DeleteDomain
# verifies(L2): aws/opensearch: ListDomainNames, AddTags, RemoveTags, ListTags, ListVersions, GetCompatibleVersions
# verifies(L2): aws/opensearchdata: EsGetRoot, EsHeadRoot, EsGetPath, EsHeadPath, EsPostPath, EsPutPath, EsDeletePath
"""Amazon OpenSearch Service: domains with boto3, their endpoints with opensearch-py. The data
tests use a stand-in server; `real_` tests need a container engine and run only where
MCLE_TEST_SIDECARS names its CLI (the `sidecars` CI job)."""

import json
import os
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError
from conftest import start
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import ResourceControllerV2
from opensearchpy import AuthorizationException, OpenSearch, RequestsAWSV4SignerAuth, RequestsHttpConnection

REAL = os.environ.get("MCLE_TEST_SIDECARS")
REGION = "us-east-1"


def client(service, url, key="test", secret="test"):
    return boto3.client(service, endpoint_url=url, region_name=REGION, aws_access_key_id=key,
                        aws_secret_access_key=secret, config=Config(retries={"max_attempts": 1}))


def data(url, domain, key="test", secret="test"):
    """opensearch-py at a domain's path-form endpoint, signing with SigV4."""
    credentials = boto3.Session(aws_access_key_id=key, aws_secret_access_key=secret).get_credentials()
    return OpenSearch(hosts=[{"host": "localhost", "port": urlsplit(url).port}],
                      url_prefix=f"/_aws-es/{REGION}/{domain}",
                      http_auth=RequestsAWSV4SignerAuth(credentials, REGION, "es"),
                      connection_class=RequestsHttpConnection, max_retries=0, timeout=60)


def raw(url, path, host=None, method="GET"):
    """An unsigned request; `(status, body)`."""
    request = urllib.request.Request(url + path, method=method, headers={"Host": host} if host else {})
    try:
        with urllib.request.urlopen(request) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()


def wait_ready(es, name, seconds=30):
    deadline = time.time() + seconds
    while True:
        status = es.describe_domain(DomainName=name)["DomainStatus"]
        if not status["Processing"]:
            return status
        assert time.time() < deadline, status
        time.sleep(0.2)


class Fake(BaseHTTPRequestHandler):
    """Answers as OpenSearch would and records what arrived."""

    protocol_version = "HTTP/1.1"

    def answer(self):
        body = self.rfile.read(int(self.headers.get("content-length") or 0))
        self.server.seen.append((self.command, self.path, dict(self.headers), body))
        reply = b"health status index\n" if self.path.startswith("/_cat") else json.dumps(
            {"acknowledged": True, "path": self.path}).encode()
        self.send_response(200)
        self.send_header("content-type", "text/plain" if self.path.startswith("/_cat") else "application/json")
        self.send_header("content-length", str(len(reply)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(reply)

    do_GET = do_PUT = do_POST = do_DELETE = do_HEAD = answer

    def log_message(self, *args):
        pass


@pytest.fixture
def fake():
    server = ThreadingHTTPServer(("127.0.0.1", 0), Fake)
    server.seen = []
    server.handle_error = lambda *args: None  # probes hang up early
    threading.Thread(target=server.serve_forever, daemon=True).start()
    yield server
    server.shutdown()


def external(fake, extra=None):
    port = fake.server_address[1]
    return start({"MCLE_EXTERNAL_OPENSEARCH_URL": f"http://admin:s3cret%21@127.0.0.1:{port}", **(extra or {})})


def test_domain_lifecycle_tags_and_versions():
    with started(start()) as url:
        lifecycle(url)


def lifecycle(url):
    es = client("opensearch", url)
    created = es.create_domain(DomainName="logs", EngineVersion="OpenSearch_2.19",
                               ClusterConfig={"InstanceCount": 3},
                               AdvancedSecurityOptions={"Enabled": True, "MasterUserOptions": {
                                   "MasterUserName": "a", "MasterUserPassword": "Secret-pass-1"}},
                               TagList=[{"Key": "team", "Value": "a"}])["DomainStatus"]
    assert created["ARN"].endswith(":domain/logs") and not created["Processing"]
    assert created["Endpoint"].startswith("search-logs-") and created["Endpoint"].endswith(".es.amazonaws.com")
    assert created["ClusterConfig"] == {"InstanceType": "r6g.large.search", "InstanceCount": 3,
                                        "DedicatedMasterEnabled": False, "ZoneAwarenessEnabled": False}
    assert "Secret-pass-1" not in json.dumps(es.describe_domain(DomainName="logs")["DomainStatus"], default=str)
    with pytest.raises(es.exceptions.ResourceAlreadyExistsException):
        es.create_domain(DomainName="logs")
    with pytest.raises(es.exceptions.ValidationException):
        es.create_domain(DomainName="Bad_Name")
    with pytest.raises(es.exceptions.ValidationException):
        es.create_domain(DomainName="other", EngineVersion="OpenSearch_9.9")
    with pytest.raises(es.exceptions.ValidationException):
        es.create_domain(DomainName="other", AccessPolicies="not json")

    es.create_domain(DomainName="old", EngineVersion="Elasticsearch_7.10")
    names = es.list_domain_names()["DomainNames"]
    assert {(d["DomainName"], d["EngineType"]) for d in names} == {("logs", "OpenSearch"), ("old", "Elasticsearch")}
    assert [d["DomainName"] for d in es.list_domain_names(EngineType="Elasticsearch")["DomainNames"]] == ["old"]
    both = es.describe_domains(DomainNames=["logs", "old", "none"])["DomainStatusList"]
    assert {d["DomainName"] for d in both} == {"logs", "old"}

    policy = json.dumps({"Version": "2012-10-17", "Statement": [
        {"Effect": "Allow", "Principal": {"AWS": "*"}, "Action": "es:ESHttpGet", "Resource": created["ARN"] + "/*"}]})
    updated = es.update_domain_config(DomainName="logs", AccessPolicies=policy,
                                      ClusterConfig={"InstanceType": "t3.small.search"})["DomainConfig"]
    assert updated["AccessPolicies"]["Options"] == policy
    config = es.describe_domain_config(DomainName="logs")["DomainConfig"]
    assert config["ClusterConfig"]["Options"]["InstanceType"] == "t3.small.search"
    assert config["ClusterConfig"]["Options"]["InstanceCount"] == 3
    assert config["AccessPolicies"]["Status"]["State"] == "Active"

    es.add_tags(ARN=created["ARN"], TagList=[{"Key": "env", "Value": "t"}, {"Key": "team", "Value": "b"}])
    es.remove_tags(ARN=created["ARN"], TagKeys=["env"])
    assert es.list_tags(ARN=created["ARN"])["TagList"] == [{"Key": "team", "Value": "b"}]

    assert "OpenSearch_2.19" in es.list_versions()["Versions"]
    compatible = es.get_compatible_versions(DomainName="logs")["CompatibleVersions"]
    assert compatible == [{"SourceVersion": "OpenSearch_2.19", "TargetVersions": []}]

    # Without a server the endpoint says what to start MCLE with.
    status, body = raw(url, f"/_aws-es/{REGION}/logs/_cluster/health", host=None)
    assert status in (403, 501), body

    assert es.delete_domain(DomainName="logs")["DomainStatus"]["Deleted"]
    with pytest.raises(es.exceptions.ResourceNotFoundException):
        es.describe_domain(DomainName="logs")


def test_endpoint_without_a_server_names_sidecars(mcle):
    es = client("opensearch", mcle)
    es.create_domain(DomainName="nosrv")
    try:
        status, body = raw(mcle, f"/_aws-es/{REGION}/nosrv/_cluster/health")
        assert status == 501 and b"--sidecars" in body
    finally:
        es.delete_domain(DomainName="nosrv")


def test_endpoint_forwards_to_the_server(fake):
    with started(external(fake)) as url:
        es = client("opensearch", url)
        es.create_domain(DomainName="docs")
        status = wait_ready(es, "docs")
        port = urlsplit(url).port
        assert status["Endpoint"].startswith("search-docs-")
        assert status["Endpoint"].endswith(f".{REGION}.es.localhost:{port}")

        os_client = data(url, "docs")
        assert os_client.index(index="books", id="1", body={"title": "a"}, refresh=True)["acknowledged"]
        os_client.bulk(body=[{"index": {"_index": "books"}}, {"title": "b"}])
        assert os_client.indices.exists(index="books")
        assert os_client.ping() and os_client.info()["path"] == "/"
        os_client.delete(index="books", id="1")
        assert os_client.cat.indices() == "health status index\n"
        method, path, headers, body = fake.seen[0]
        assert (method, path) == ("PUT", "/books/_doc/1?refresh=true")
        assert json.loads(body) == {"title": "a"}
        sent = {k.lower(): v for k, v in headers.items()}
        # The caller's signature stays with MCLE; the server gets its own credentials.
        assert sent["authorization"] == "Basic YWRtaW46czNjcmV0IQ=="
        assert fake.seen[1][3].count(b"\n") == 2

        # The endpoint's own host name, unsigned (not enforced by default).
        answered, reply = raw(url, "/%3Cdate%3E/_search?q=a%26b", host=status["Endpoint"])
        assert answered == 200 and json.loads(reply)["path"] == "/%3Cdate%3E/_search?q=a%26b"

        # One external server holds one domain.
        es.create_domain(DomainName="second")
        wait_ready(es, "second")
        answered, reply = raw(url, f"/_aws-es/{REGION}/second/books")
        assert answered == 503 and b"serves one domain" in reply
        assert raw(url, f"/_aws-es/{REGION}/none/books")[0] == 404


def test_endpoint_is_judged_under_enforce(fake):
    with started(external(fake, {"MCLE_IAM": "enforce"})) as url:
        es, iam = client("opensearch", url), client("iam", url)
        arn = es.create_domain(DomainName="sec")["DomainStatus"]["ARN"]
        wait_ready(es, "sec")

        def user(name, statements):
            iam.create_user(UserName=name)
            iam.put_user_policy(UserName=name, PolicyName="p", PolicyDocument=json.dumps(
                {"Version": "2012-10-17", "Statement": statements}))
            key = iam.create_access_key(UserName=name)["AccessKey"]
            return data(url, "sec", key["AccessKeyId"], key["SecretAccessKey"])

        allow = {"Effect": "Allow", "Action": "es:ESHttp*", "Resource": f"{arn}/*"}
        reader = user("reader", [{"Effect": "Allow", "Action": "es:ESHttpGet", "Resource": f"{arn}/public/*"}])
        reader.get(index="public", id="1")
        for refused in (lambda: reader.get(index="secret", id="1"),
                        lambda: reader.index(index="public", id="1", body={})):
            with pytest.raises(AuthorizationException):
                refused()

        writer = user("writer", [allow, {"Effect": "Deny", "Action": "es:*", "Resource": f"{arn}/secret*"}])
        writer.index(index="public", id="1", body={})
        seen = len(fake.seen)
        # A list, a wildcard and `_all` could each reach the denied index.
        for index in ("secret", "public,secret", "sec*", "_all"):
            with pytest.raises(AuthorizationException):
                writer.search(index=index)
        assert len(fake.seen) == seen

        nobody = user("nobody", [])
        with pytest.raises(AuthorizationException):
            nobody.cluster.health()
        # Unsigned requests get only what the domain's access policy grants everyone.
        assert raw(url, f"/_aws-es/{REGION}/sec/public/_search")[0] == 403
        es.update_domain_config(DomainName="sec", AccessPolicies=json.dumps({"Statement": [
            {"Effect": "Allow", "Principal": "*", "Action": "es:ESHttpGet", "Resource": f"{arn}/*"},
            {"Effect": "Deny", "Principal": "*", "Action": "es:*", "Resource": f"{arn}/secret/*"}]}))
        assert raw(url, f"/_aws-es/{REGION}/sec/public/_search")[0] == 200
        assert raw(url, f"/_aws-es/{REGION}/sec/public/_doc/1", method="DELETE")[0] == 403
        assert raw(url, f"/_aws-es/{REGION}/sec/secret/_search")[0] == 403
        # Judged on the name the server will read, not on how it is written.
        assert raw(url, f"/_aws-es/{REGION}/sec/%73ecret/_search")[0] == 403
        assert raw(url, f"/_aws-es/{REGION}/sec//secret/_search")[0] == 403
        # The policy's allow and deny apply to IAM principals too.
        nobody.get(index="public", id="1")
        with pytest.raises(AuthorizationException):
            reader.get(index="secret", id="1")


def stand_in(tmp_path, port):
    """A container CLI whose containers are the server at `port`."""
    log = tmp_path / "calls"
    cli = tmp_path / "docker"
    cli.write_text(f'#!/bin/sh\necho "$@" >> {log}\ncase "$1" in\n  run) echo c0ffee ;;\n'
                   f'  port) echo 127.0.0.1:{port} ;;\nesac\n')
    cli.chmod(0o755)
    return cli, lambda: log.read_text().splitlines() if log.exists() else []


def removals(calls, count, seconds=10):
    deadline = time.time() + seconds
    while sum(c.split().count("c0ffee") for c in calls() if c.startswith("rm ")) < count:
        assert time.time() < deadline, calls()
        time.sleep(0.1)


@pytest.mark.skipif(sys.platform == "win32", reason="the stand-in CLI is a shell script")
def test_a_container_per_domain_goes_on_delete_and_reset(fake, tmp_path):
    cli, calls = stand_in(tmp_path, fake.server_address[1])
    with started(start({"MCLE_SIDECARS": str(cli)})) as url:
        es = client("opensearch", url)
        es.create_domain(DomainName="one", EngineVersion="OpenSearch_2.11")
        es.create_domain(DomainName="two")
        for name in ("one", "two"):
            wait_ready(es, name)
        runs = [c for c in calls() if c.startswith("run ")]
        assert len(runs) == 2 and all("-p 127.0.0.1::9200" in c and "discovery.type=single-node" in c for c in runs)
        assert {c.split()[-1] for c in runs} == {"opensearchproject/opensearch:2.19.9",
                                                 "opensearchproject/opensearch:3.10.1"}
        assert data(url, "one").cluster.health()["acknowledged"]
        # A snapshot loaded elsewhere starts the domains' servers there.
        with urllib.request.urlopen(f"{url}/_mcle/state/export") as r:
            snapshot = r.read()
        with started(start({"MCLE_SIDECARS": str(cli)})) as other:
            urllib.request.urlopen(urllib.request.Request(
                f"{other}/_mcle/state/import", data=snapshot, method="POST"))
            wait_ready(client("opensearch", other), "two")
            assert data(other, "two").cluster.health()["acknowledged"]
        assert len([c for c in calls() if c.startswith("run ")]) == 4
        es.delete_domain(DomainName="one")
        removals(calls, 3)  # two from the other instance, stopped above
        urllib.request.urlopen(urllib.request.Request(f"{url}/_mcle/reset", method="POST"))
        removals(calls, 4)
    # OpenSearch 1.x has no server, so no container is started for it.
    with started(start({"MCLE_SIDECARS": str(cli)})) as url:
        es = client("opensearch", url)
        es.create_domain(DomainName="old", EngineVersion="OpenSearch_1.3")
        status, body = raw(url, f"/_aws-es/{REGION}/old/_search")
        assert status == 501 and b"OpenSearch_1.3" in body
    assert len([c for c in calls() if c.startswith("run ")]) == 4


def ibm(url):
    rc = ResourceControllerV2(authenticator=IAMAuthenticator("any-api-key", url=url))
    rc.set_service_url(url)
    return rc


def ibm_elasticsearch(rc):
    """An instance and the `https` connection of a key of it."""
    inst = rc.create_resource_instance(name="es", target="us-south", resource_group="rg1",
                                       resource_plan_id="databases-for-elasticsearch-standard").get_result()
    key = rc.create_resource_key(name="k", source=inst["id"]).get_result()
    return inst, key["credentials"]["connection"]["https"]


@pytest.mark.skipif(sys.platform == "win32", reason="the stand-in CLI is a shell script")
def test_elasticsearch_runs_opensearch_and_the_log_says_so(fake, tmp_path, capfd):
    cli, calls = stand_in(tmp_path, fake.server_address[1])
    notice = "instead of Elasticsearch"
    with started(start({"MCLE_SIDECARS": str(cli)})) as url:
        es = client("opensearch", url)
        es.create_domain(DomainName="plain", EngineVersion="OpenSearch_2.19")
        wait_ready(es, "plain")
        assert notice not in "".join(capfd.readouterr())

        es.create_domain(DomainName="old", EngineVersion="Elasticsearch_7.10")
        assert wait_ready(es, "old")["EngineVersion"] == "Elasticsearch_7.10"
        assert data(url, "old").cluster.health()["acknowledged"]
        assert f"{notice} 7.10" in "".join(capfd.readouterr())

        rc = ibm(url)
        inst, conn = ibm_elasticsearch(rc)
        assert f"{notice} 8.15" in "".join(capfd.readouterr())
        assert conn["scheme"] == "http" and conn["hosts"] == [
            {"hostname": "127.0.0.1", "port": fake.server_address[1]}]
        assert conn["composed"][0].startswith("http://ibm_cloud_")
        runs = [c for c in calls() if c.startswith("run ")]
        assert [c.split()[-1] for c in runs] == ["opensearchproject/opensearch:2.19.9"] * 3
        assert ["compatibility.override_main_response_version=true" in c for c in runs] == [False, True, True]
        rc.delete_resource_instance(id=inst["guid"])
        removals(calls, 1)


def test_ibm_elasticsearch_on_an_external_server(fake):
    with started(external(fake)) as url:
        rc = ibm(url)
        _, conn = ibm_elasticsearch(rc)
        assert conn["authentication"]["username"] == "admin" and conn["authentication"]["password"] == "s3cret!"
        # Two deployments' indices could not be told apart on one server.
        with pytest.raises(Exception, match="another one has it"):
            ibm_elasticsearch(rc)


class started:
    def __init__(self, generator):
        self.generator = generator

    def __enter__(self):
        return next(self.generator)

    def __exit__(self, *exc):
        next(self.generator, None)


@pytest.mark.skipif(not REAL, reason="set MCLE_TEST_SIDECARS to a container CLI")
def test_real_opensearch_indexes_and_searches():
    with started(start({"MCLE_SIDECARS": REAL, "MCLE_SIDECAR_TIMEOUT": "180"})) as url:
        es = client("opensearch", url)
        es.create_domain(DomainName="real")
        try:
            wait_ready(es, "real", seconds=240)
            os_client = data(url, "real")
            try:
                os_client.index(index="books", id="1", body={"title": "dune"}, refresh=True)
                os_client.bulk(body=[{"index": {"_index": "books", "_id": "2"}}, {"title": "emma"}], refresh=True)
                hits = os_client.search(index="books", body={"query": {"match": {"title": "dune"}}})["hits"]["hits"]
                assert [h["_id"] for h in hits] == ["1"]
                assert os_client.count(index="books")["count"] == 2
                assert os_client.info()["version"]["number"] == "3.10.1"
            except Exception as e:
                logs = subprocess.run(f"{REAL} ps -q --filter label=mcle.key | xargs -r -n1 {REAL} logs --tail 80",
                                      shell=True, capture_output=True, text=True)
                raise AssertionError(f"{e!r}\n{logs.stdout}{logs.stderr}") from e
        finally:
            es.delete_domain(DomainName="real")


@pytest.mark.skipif(not REAL, reason="set MCLE_TEST_SIDECARS to a container CLI")
def test_real_opensearch_in_place_of_elasticsearch():
    with started(start({"MCLE_SIDECARS": REAL, "MCLE_SIDECAR_TIMEOUT": "180"})) as url:
        es = client("opensearch", url)
        es.create_domain(DomainName="old", EngineVersion="Elasticsearch_7.10")
        wait_ready(es, "old", seconds=240)
        old = data(url, "old")
        assert old.info()["version"]["number"] == "7.10.2"
        old.index(index="books", id="1", body={"title": "dune"}, refresh=True)
        assert old.count(index="books")["count"] == 1
        es.delete_domain(DomainName="old")

        rc = ibm(url)
        rc.set_http_config({"timeout": 240})
        inst, conn = ibm_elasticsearch(rc)
        login = conn["authentication"]
        direct = OpenSearch([{"host": h["hostname"], "port": h["port"]} for h in conn["hosts"]],
                            http_auth=(login["username"], login["password"]), timeout=60)
        direct.index(index="books", id="1", body={"title": "emma"}, refresh=True)
        assert direct.count(index="books")["count"] == 1
        rc.delete_resource_instance(id=inst["guid"])
