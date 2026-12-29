"""Run with the plugin installed and MCLE_BIN pointing at a built binary."""

import io
import json
import os
import urllib.request
import zipfile
from datetime import timedelta

import boto3
import pytest
from botocore.exceptions import ClientError

from mcle_testing import Instance, McleError
from mcle_testing.client import _is_gap

_HTTP = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def gcp_create_bucket(url, name, headers=None):
    """A client that cannot use the sandbox's access key."""
    req = urllib.request.Request(
        f"{url}/storage/v1/b?project=mcle-project",
        data=json.dumps({"name": name}).encode(),
        headers={"content-type": "application/json", "authorization": "Bearer t", **(headers or {})},
    )
    _HTTP.open(req).read()


def gcp_buckets(url):
    req = urllib.request.Request(
        f"{url}/storage/v1/b?project=mcle-project", headers={"authorization": "Bearer t"}
    )
    return [b["name"] for b in json.load(_HTTP.open(req)).get("items", [])]


def unemulated_call():
    with pytest.raises(ClientError):
        boto3.client("translate").list_terminologies()


# Two tests sharing the default boto3 session must not share a sandbox.
@pytest.mark.parametrize("turn", [1, 2])
def test_tests_are_isolated(mcle_sandbox, turn):
    assert os.environ["AWS_ACCESS_KEY_ID"] == mcle_sandbox.access_key
    assert boto3.client("s3").list_buckets()["Buckets"] == []
    boto3.client("s3").create_bucket(Bucket="same-name")
    assert gcp_buckets(mcle_sandbox.url) == []
    gcp_create_bucket(mcle_sandbox.url, "gcp-bucket")
    assert mcle_sandbox.requests(service="s3")


def test_no_gaps_passes(mcle_sandbox):
    boto3.client("s3").create_bucket(Bucket="fine")
    mcle_sandbox.assert_no_gaps("L2")


def test_gaps_name_the_operations(mcle_sandbox):
    unemulated_call()
    with pytest.raises(AssertionError, match="aws/translate/.*not implemented, 1 call"):
        mcle_sandbox.assert_no_gaps("L1")


def test_gaps_of_other_sandboxes_are_not_judged(mcle, mcle_sandbox):
    with mcle.sandbox() as other:
        other_translate = boto3.client(
            "translate", aws_access_key_id=other.access_key, aws_secret_access_key="test"
        )
        with pytest.raises(ClientError):
            other_translate.list_terminologies()
        assert [g.service for g in other.gaps()] == ["translate"]
    boto3.client("s3").list_buckets()
    mcle_sandbox.assert_no_gaps()


def test_default_sandbox_calls_count_only_from_this_test(mcle):
    unemulated = f"{mcle.url}/v1/projects/p/locations/l/nothing"

    def call():
        req = urllib.request.Request(unemulated, headers={"x-mcle-cloud": "gcp"})
        with pytest.raises(urllib.error.HTTPError):
            _HTTP.open(req)

    call()
    with mcle.sandbox() as sandbox:
        assert sandbox.gaps() == []
        call()
        assert [g.cloud for g in sandbox.gaps()] == ["gcp"]


def test_no_recorded_calls_is_a_failure(mcle_sandbox):
    with pytest.raises(AssertionError, match="recorded no calls"):
        mcle_sandbox.assert_no_gaps()
    mcle_sandbox.assert_no_gaps(allow_no_calls=True)


def test_reset_does_not_forget_gaps(mcle_sandbox):
    unemulated_call()
    boto3.client("s3").create_bucket(Bucket="gone")
    mcle_sandbox.reset()
    assert boto3.client("s3").list_buckets()["Buckets"] == []
    assert [g.service for g in mcle_sandbox.gaps()] == ["translate"]


def test_level_is_checked(mcle_sandbox):
    with pytest.raises(ValueError):
        mcle_sandbox.gaps("L3")


def test_stored_only_data_operations_fail_l2_but_not_l1():
    entry = {"level": "L1", "plane": "Data"}
    assert _is_gap(entry, "L2") and not _is_gap(entry, "L1")
    assert not _is_gap({"level": "L1", "plane": "Control"}, "L2")


def test_messages_invocations_and_mailbox(mcle_sandbox):
    sqs = boto3.client("sqs")
    queue = sqs.create_queue(QueueName="jobs")["QueueUrl"]
    sqs.send_message(QueueUrl=queue, MessageBody="hello")
    assert [m["body"] for m in mcle_sandbox.messages(service="sqs", name="jobs")] == ["hello"]
    assert "Messages" in sqs.receive_message(QueueUrl=queue), "reading must not consume"

    code = io.BytesIO()
    with zipfile.ZipFile(code, "w") as z:
        z.writestr("h.py", "def handler(event, context):\n    return event\n")
    lam = boto3.client("lambda")
    lam.create_function(
        FunctionName="echo",
        Runtime="python3.12",
        Role="arn:aws:iam::000000000000:role/r",
        Handler="h.handler",
        Code={"ZipFile": code.getvalue()},
    )
    lam.invoke(FunctionName="echo", Payload=b'{"n": 1}')
    (call,) = mcle_sandbox.invocations(name="echo")
    assert "1" in json.dumps(call["result"])
    assert mcle_sandbox.mailbox() == []


def test_mailbox_shows_sent_mail(mcle_sandbox):
    ses = boto3.client("ses")
    ses.verify_email_identity(EmailAddress="app@example.com")
    ses.send_email(
        Source="app@example.com",
        Destination={"ToAddresses": ["a@example.net"]},
        Message={"Subject": {"Data": "Reset"}, "Body": {"Text": {"Data": "link"}}},
    )
    (mail,) = mcle_sandbox.mailbox()
    assert (mail["channel"], mail["to"], mail["subject"], mail["text"]) == ("email", ["a@example.net"], "Reset", "link")
    mcle_sandbox.reset()
    assert mcle_sandbox.mailbox() == []


def test_faults_end_with_the_sandbox(mcle):
    with mcle.sandbox() as sandbox:
        s3 = boto3.client("s3", aws_access_key_id=sandbox.access_key, aws_secret_access_key="t")
        sandbox.faults({"service": "s3", "error": {"code": "SlowDown", "status": 503}})
        with pytest.raises(ClientError, match="SlowDown"):
            s3.list_buckets()
        # An injected error is not a gap.
        assert sandbox.gaps() == []
    assert mcle.faults() == []


def test_advance_clock(monkeypatch):
    monkeypatch.setenv("MCLE_CLOCK", "fixed:2030-01-01T00:00:00Z")
    instance = Instance()
    try:
        sqs = boto3.client(
            "sqs", endpoint_url=instance.client.url, region_name="us-east-1",
            aws_access_key_id="test", aws_secret_access_key="test",
        )
        queue = sqs.create_queue(QueueName="later")["QueueUrl"]
        sqs.send_message(QueueUrl=queue, MessageBody="x", DelaySeconds=900)
        assert "Messages" not in sqs.receive_message(QueueUrl=queue)
        instance.client.advance_clock(timedelta(minutes=16))
        assert "Messages" in sqs.receive_message(QueueUrl=queue)
    finally:
        instance.stop()


def test_advancing_the_real_clock_is_refused(mcle):
    if os.environ.get("MCLE_CLOCK", "real") != "real":
        pytest.skip("the session's instance has a fixed clock")
    with pytest.raises(McleError, match="did not move"):
        mcle.advance_clock(3600)


def test_variables_are_set_and_restored(pytester, monkeypatch):
    monkeypatch.delenv("MCLE_ENDPOINT", raising=False)
    monkeypatch.setenv("AWS_ENDPOINT_URL_S3", "http://elsewhere.invalid")
    monkeypatch.setenv("AWS_SESSION_TOKEN", "stale")
    monkeypatch.setenv("AWS_ACCESS_KEY_ID", "mine")
    pytester.makeconftest(
        """
        import os, pathlib
        def pytest_unconfigure(config):
            keys = ("AWS_ACCESS_KEY_ID", "AWS_ENDPOINT_URL_S3", "AWS_ENDPOINT_URL", "MCLE_SANDBOX")
            pathlib.Path("after.txt").write_text(repr([os.environ.get(k) for k in keys]))
        """
    )
    pytester.makepyfile(
        """
        import boto3, os

        def test_inside(mcle_sandbox):
            assert "AWS_SESSION_TOKEN" not in os.environ
            assert "AWS_ENDPOINT_URL_S3" not in os.environ
            boto3.client("s3").list_buckets()
            mcle_sandbox.assert_no_gaps()

        def test_between(mcle):
            assert os.environ["AWS_ACCESS_KEY_ID"] == "test"
            assert "MCLE_SANDBOX" not in os.environ
            assert os.environ["MCLE_KAFKA_BOOTSTRAP"].startswith("127.0.0.1:")
        """
    )
    pytester.runpytest_subprocess().assert_outcomes(passed=2)
    assert (pytester.path / "after.txt").read_text() == repr(
        ["mine", "http://elsewhere.invalid", os.environ.get("AWS_ENDPOINT_URL"), None]
    )


def test_each_xdist_worker_has_its_own_instance(pytester, monkeypatch):
    pytest.importorskip("xdist")
    monkeypatch.delenv("MCLE_ENDPOINT", raising=False)
    pytester.makepyfile(
        """
        import boto3, os, pathlib, pytest, time

        @pytest.mark.parametrize("n", range(12))
        def test_it(mcle_sandbox, n):
            s3 = boto3.client("s3")
            assert s3.list_buckets()["Buckets"] == []
            s3.create_bucket(Bucket="same")
            time.sleep(0.05)
            mcle_sandbox.assert_no_gaps()
            pathlib.Path(f"url-{os.environ['PYTEST_XDIST_WORKER']}").write_text(mcle_sandbox.url)
        """
    )
    pytester.runpytest_subprocess("-n", "3").assert_outcomes(passed=12)
    urls = [p.read_text() for p in pytester.path.glob("url-*")]
    assert len(urls) > 1 and len(set(urls)) == len(urls)


def test_attached_to_a_shared_instance(pytester, monkeypatch):
    shared = Instance()
    try:
        monkeypatch.setenv("MCLE_ENDPOINT", shared.client.url)
        pytester.makepyfile(
            """
            import boto3, urllib.request, urllib.error

            def test_attached(mcle, mcle_sandbox):
                assert not mcle.owned
                boto3.client("s3").create_bucket(Bucket="mine")
                req = urllib.request.Request(mcle.url + "/v1/nothing", headers={"x-mcle-cloud": "gcp"})
                try:
                    urllib.request.build_opener(urllib.request.ProxyHandler({})).open(req)
                except urllib.error.HTTPError:
                    pass
                mcle_sandbox.assert_no_gaps()
            """
        )
        result = pytester.runpytest_subprocess()
        result.assert_outcomes(passed=1, warnings=1)
        result.stdout.fnmatch_lines(["*shared default sandbox*"])
        assert shared.client._call("GET", "sandboxes") == []
    finally:
        shared.stop()


def test_missing_binary_is_explained(pytester, monkeypatch):
    monkeypatch.delenv("MCLE_ENDPOINT", raising=False)
    monkeypatch.setenv("MCLE_BIN", "/nonexistent/mcle")
    pytester.makepyfile("def test_it(mcle): pass")
    result = pytester.runpytest_subprocess()
    result.assert_outcomes(errors=1)
