# verifies(L2): oci/connectorhub: CreateServiceConnector, GetServiceConnector, ListServiceConnectors, UpdateServiceConnector, DeleteServiceConnector
# verifies(L2): oci/connectorhub: ActivateServiceConnector, DeactivateServiceConnector, ChangeServiceConnectorCompartment
# verifies(L2): oci/connectorhub: GetWorkRequest, ListWorkRequests, ListWorkRequestErrors, ListWorkRequestLogs
"""OCI Connector Hub with the OCI SDK: stream messages reach each kind of target."""
import base64
import gzip
import json
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, HTTPServer

import oci
import pytest
from conftest import start
from test_oci_iam import TENANCY
from test_oci_iam_compartments import Tenant, enforce

M = oci.sch.models
F = oci.functions.models
NO_RETRY = oci.retry.NoneRetryStrategy()
COMP = "ocid1.compartment.oc1..hub"


class Stack:
    def __init__(self, url, tmp_path):
        t = self.tenant = Tenant(url, tmp_path)
        kw = dict(signer=t.admin, service_endpoint=url, retry_strategy=NO_RETRY)
        self.hub = oci.sch.ServiceConnectorClient(t.cfg, **kw)
        self.admin = oci.streaming.StreamAdminClient(t.cfg, **kw)
        self.data = oci.streaming.StreamClient(t.cfg, **kw)
        self.topics = oci.ons.NotificationControlPlaneClient(t.cfg, **kw)
        self.subs = oci.ons.NotificationDataPlaneClient(t.cfg, **kw)
        self.os = oci.object_storage.ObjectStorageClient(t.cfg, **kw)
        self.functions = oci.functions.FunctionsManagementClient(t.cfg, **kw)

    def stream(self, name, compartment=COMP):
        return self.admin.create_stream(oci.streaming.models.CreateStreamDetails(
            name=name, partitions=2, compartment_id=compartment)).data.id

    def put(self, stream, *values):
        entries = [oci.streaming.models.PutMessagesDetailsEntry(value=base64.b64encode(v.encode()).decode())
                   for v in values]
        self.data.put_messages(stream, oci.streaming.models.PutMessagesDetails(messages=entries))

    def read(self, stream):
        out = []
        for partition in ("0", "1"):
            cursor = self.data.create_cursor(stream, oci.streaming.models.CreateCursorDetails(
                partition=partition, type="TRIM_HORIZON")).data.value
            out += [base64.b64decode(m.value).decode() for m in self.data.get_messages(stream, cursor).data]
        return sorted(out)

    def connect(self, name, stream, target, cursor="TRIM_HORIZON", compartment=COMP, **kw):
        source = M.StreamingSourceDetails(stream_id=stream, cursor=M.TrimHorizonStreamingCursor()
                                          if cursor == "TRIM_HORIZON" else M.LatestStreamingCursor())
        made = self.hub.create_service_connector(M.CreateServiceConnectorDetails(
            display_name=name, compartment_id=compartment, source=source, target=target, **kw))
        work = self.hub.get_work_request(made.headers["opc-work-request-id"]).data
        assert work.status == "SUCCEEDED", work
        return work.resources[0].identifier


def refused(status, call):
    with pytest.raises(oci.exceptions.ServiceError) as e:
        call()
    assert e.value.status == status, e.value
    return e.value


def until(ready, seconds=15):
    deadline = time.time() + seconds
    while True:
        got = ready()
        if got:
            return got
        assert time.time() < deadline, "nothing arrived"
        time.sleep(0.1)


def test_stream_to_stream_and_lifecycle(mcle, tmp_path):
    s = Stack(mcle, tmp_path)
    source, target, later = s.stream("from"), s.stream("to"), s.stream("later")
    s.put(source, "before")
    both = s.connect("copy", source, M.StreamingTargetDetails(stream_id=target))
    new_only = s.connect("new", source, M.StreamingTargetDetails(stream_id=later), cursor="LATEST")
    until(lambda: s.read(target) == ["before"])
    s.put(source, "after")
    until(lambda: s.read(target) == ["after", "before"])
    until(lambda: s.read(later) == ["after"])

    got = s.hub.get_service_connector(both).data
    assert (got.lifecycle_state, got.source.stream_id, got.target.stream_id) == ("ACTIVE", source, target)
    listed = s.hub.list_service_connectors(COMP, display_name="copy").data.items
    assert [c.id for c in listed] == [both]

    s.hub.deactivate_service_connector(both)
    assert s.hub.get_service_connector(both).data.lifecycle_state == "INACTIVE"
    refused(409, lambda: s.hub.deactivate_service_connector(both))
    s.put(source, "paused")
    until(lambda: "paused" in s.read(later))
    assert "paused" not in s.read(target)
    # An activated connector carries on where it stopped.
    s.hub.activate_service_connector(both)
    until(lambda: s.read(target) == ["after", "before", "paused"])

    # Changes at once to different settings all survive.
    changes = [dict(display_name="renamed"), dict(description="d"), dict(freeform_tags={"a": "b"})]
    with ThreadPoolExecutor(len(changes)) as pool:
        list(pool.map(lambda c: s.hub.update_service_connector(both, M.UpdateServiceConnectorDetails(**c)), changes))
    got = s.hub.get_service_connector(both).data
    assert (got.display_name, got.description, got.freeform_tags) == ("renamed", "d", {"a": "b"})

    moved = "ocid1.compartment.oc1..moved"
    s.hub.change_service_connector_compartment(both, M.ChangeServiceConnectorCompartmentDetails(compartment_id=moved))
    assert [c.id for c in s.hub.list_service_connectors(moved).data.items] == [both]

    work = s.hub.list_work_requests(COMP).data.items
    assert work and s.hub.list_work_request_errors(work[0].id).data.items == []
    assert s.hub.list_work_request_logs(work[0].id).data.items == []

    s.hub.delete_service_connector(new_only)
    assert s.hub.get_service_connector(new_only).data.lifecycle_state == "DELETED"
    s.put(source, "gone")
    until(lambda: "gone" in s.read(target))
    assert "gone" not in s.read(later)
    refused(404, lambda: s.hub.delete_service_connector(new_only))

    refused(400, lambda: s.connect("loop", source, M.StreamingTargetDetails(stream_id=source)))
    refused(404, lambda: s.connect("nowhere", source, M.StreamingTargetDetails(stream_id="ocid1.stream.oc1..no")))
    refused(400, lambda: s.connect("logs", source, M.LoggingAnalyticsTargetDetails(log_group_id="ocid1.x.oc1..y")))
    refused(400, lambda: s.connect("task", source, M.StreamingTargetDetails(stream_id=target),
                                   tasks=[M.FunctionTaskDetails(function_id="ocid1.fnfunc.oc1..f")]))


def test_stream_to_bucket_topic_and_function(mcle, tmp_path):
    s = Stack(mcle, tmp_path)
    source = s.stream("feed")
    s.os.create_bucket("n", oci.object_storage.models.CreateBucketDetails(name="sink", compartment_id=COMP))
    namespace = s.os.get_namespace().data
    s.os.create_bucket(namespace, oci.object_storage.models.CreateBucketDetails(name="archive", compartment_id=COMP))

    seen = []

    class Hook(BaseHTTPRequestHandler):
        def do_POST(self):
            seen.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
            self.send_response(200)
            self.end_headers()

        def log_message(self, *a):
            pass

    server = HTTPServer(("127.0.0.1", 0), Hook)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    topic = s.topics.create_topic(oci.ons.models.CreateTopicDetails(name="hub", compartment_id=COMP)).data.topic_id
    s.subs.create_subscription(oci.ons.models.CreateSubscriptionDetails(
        topic_id=topic, compartment_id=COMP, protocol="CUSTOM_HTTPS",
        endpoint=f"http://127.0.0.1:{server.server_port}/"))

    out = tmp_path / "seen"
    code = f"def handler(event, context):\n    open({str(out)!r}, 'w').write(str([e['value'] for e in event]))\n    return {{}}\n"
    app = s.functions.create_application(F.CreateApplicationDetails(
        compartment_id=COMP, display_name="hub-app", subnet_ids=[])).data
    image = "data:text/x-python;base64," + base64.b64encode(code.encode()).decode()
    # Newer SDKs replaced the `image` argument with typed source details.
    if hasattr(F, "CreateContainerImageFunctionSourceDetails"):
        source_of = {"source_details": F.CreateContainerImageFunctionSourceDetails(image=image)}
    else:
        source_of = {"image": image}
    function = s.functions.create_function(F.CreateFunctionDetails(
        application_id=app.id, display_name="consume", memory_in_mbs=128, **source_of)).data

    s.connect("to-bucket", source, M.ObjectStorageTargetDetails(bucket_name="archive", object_name_prefix="logs"))
    s.connect("to-topic", source, M.NotificationsTargetDetails(topic_id=topic))
    s.connect("to-function", source, M.FunctionsTargetDetails(function_id=function.id))
    refused(404, lambda: s.connect("no-bucket", source, M.ObjectStorageTargetDetails(bucket_name="absent")))
    s.put(source, '{"n": 1}')

    names = until(lambda: [o.name for o in s.os.list_objects(namespace, "archive").data.objects])
    assert names[0].startswith("logs/ocid1.serviceconnector.") and names[0].endswith(".data.gz")
    lines = gzip.decompress(s.os.get_object(namespace, "archive", names[0]).data.content).decode().splitlines()
    record = json.loads(lines[0])
    assert (record["stream"], base64.b64decode(record["value"])) == (source, b'{"n": 1}')

    until(lambda: seen)
    assert seen == [{"n": 1}]
    until(lambda: out.exists() and out.read_text(), 30)
    assert out.read_text() == str([base64.b64encode(b'{"n": 1}').decode()])
    server.shutdown()


def test_connector_permissions_under_enforce(tmp_path):
    for url in start():
        s = Stack(url, tmp_path)
        allowed = s.tenant.compartment(TENANCY, "hub")
        sibling = s.tenant.compartment(TENANCY, "other")
        source, target = s.stream("a", allowed), s.stream("b", allowed)

        def hub(name, *statements):
            config, signer = s.tenant.principal(name, *statements)
            return oci.sch.ServiceConnectorClient(config, signer=signer, service_endpoint=url, retry_strategy=NO_RETRY)

        grant = "Allow group {group} to %s in compartment id " + allowed
        managers = hub("managers", grant % "manage serviceconnectors")
        readers = hub("readers", grant % "read serviceconnectors")
        enforce(url)
        details = M.CreateServiceConnectorDetails(
            display_name="c", compartment_id=allowed, target=M.StreamingTargetDetails(stream_id=target),
            source=M.StreamingSourceDetails(stream_id=source, cursor=M.LatestStreamingCursor()))
        managers.create_service_connector(details)
        connector = readers.list_service_connectors(allowed).data.items[0].id
        assert readers.get_service_connector(connector).data.display_name == "c"
        for call in (lambda: readers.delete_service_connector(connector),
                     lambda: readers.deactivate_service_connector(connector),
                     lambda: readers.create_service_connector(details),
                     lambda: managers.list_service_connectors(sibling)):
            assert refused(404, call).code == "NotAuthorizedOrNotFound"
        managers.delete_service_connector(connector)
