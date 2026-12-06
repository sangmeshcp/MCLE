# verifies(L2): gcp/cloudfunctions: projects.locations.functions.generateUploadUrl, projects.locations.functions.uploadSource, projects.locations.functions.create, projects.locations.functions.get
# verifies(L2): gcp/cloudfunctions: projects.locations.functions.list, projects.locations.functions.patch, projects.locations.functions.delete
# verifies(L2): gcp/cloudfunctions: invoke.get, invoke.post, invoke.put, invoke.patch, invoke.delete, invoke.getRoot, invoke.postRoot, invoke.putRoot, invoke.patchRoot, invoke.deleteRoot
# verifies(L1): gcp/cloudfunctions: projects.locations.functions.generateDownloadUrl
import io
import json
import time
import uuid
import zipfile

import requests
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import functions_v2, pubsub_v1, storage
from google.protobuf import field_mask_pb2

PY = """
import functions_framework

@functions_framework.http
def hello(request):
    name = request.args.get("name") or (request.get_json(silent=True) or {}).get("name") or "world"
    return {"hello": name, "method": request.method, "path": request.path}
"""

NODE = """
const functions = require('@google-cloud/functions-framework');
const fs = require('fs');
functions.cloudEvent('onMessage', (event) => {
  fs.appendFileSync(process.env.OUT, Buffer.from(event.data.message.data, 'base64').toString() + '\\n');
});
"""


def zipped(files):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        for name, src in files.items():
            z.writestr(name, src)
    return buf.getvalue()


def call(mcle, url, method="GET", **kw):
    host = url.split("//", 1)[1].split("/", 1)[0]
    path = url.split(host, 1)[1]
    return requests.request(method, mcle + path, headers={"Host": host}, **kw)


def test_upload_deploy_invoke_update(mcle):
    kw = dict(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))
    c = functions_v2.FunctionServiceClient(**kw)
    parent = f"projects/p{uuid.uuid4().hex[:6]}/locations/us-central1"
    up = c.generate_upload_url(request={"parent": parent})
    assert requests.put(up.upload_url, data=zipped({"main.py": PY}), headers={"content-type": "application/zip"}).ok
    fn = c.create_function(parent=parent, function_id="hello", function={
        "build_config": {"runtime": "python312", "entry_point": "hello",
                         "source": {"storage_source": up.storage_source}},
        "service_config": {"environment_variables": {"A": "1"}, "timeout_seconds": 30},
    }).result()
    assert fn.state == functions_v2.Function.State.ACTIVE
    assert fn.service_config.uri.endswith("-uc.a.run.app") and fn.url.startswith("https://us-central1-")

    r = call(mcle, fn.service_config.uri + "/greet?name=gcp")
    assert r.status_code == 200 and r.json() == {"hello": "gcp", "method": "GET", "path": "/greet"}
    r = call(mcle, fn.url, method="POST", json={"name": "post"})
    assert r.json()["hello"] == "post"
    for m in ("PUT", "PATCH", "DELETE"):
        assert call(mcle, fn.service_config.uri + "/x", method=m).json()["method"] == m
        assert call(mcle, fn.service_config.uri, method=m).json()["path"] == "/"
    assert call(mcle, "https://nothing-abc-uc.a.run.app/").status_code == 404

    assert [f.name for f in c.list_functions(parent=parent)] == [fn.name]
    gcs = storage.Client(project="p", credentials=AnonymousCredentials(), client_options={"api_endpoint": mcle})
    bucket = gcs.create_bucket(f"src-{uuid.uuid4().hex[:8]}")
    bucket.blob("v2.zip").upload_from_string(zipped({"main.py": PY.replace('"hello": name', '"hi": name')}))
    c.update_function(function={"name": fn.name, "build_config": {
        "source": {"storage_source": {"bucket": bucket.name, "object_": "v2.zip"}}}},
        update_mask=field_mask_pb2.FieldMask(paths=["build_config.source"])).result()
    assert call(mcle, fn.service_config.uri + "/?name=v2").json()["hi"] == "v2"
    assert c.get_function(name=fn.name).build_config.runtime == "python312"
    assert c.generate_download_url(request={"name": fn.name}).download_url.endswith(":download")

    c.delete_function(name=fn.name).result()
    assert call(mcle, fn.service_config.uri).status_code == 404


def test_pubsub_event_trigger(mcle, tmp_path):
    kw = dict(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))
    c = functions_v2.FunctionServiceClient(**kw)
    project = f"p{uuid.uuid4().hex[:6]}"
    pub = pubsub_v1.PublisherClient(credentials=AnonymousCredentials(), client_options={"api_endpoint": mcle}, transport="rest")
    topic = pub.create_topic(name=f"projects/{project}/topics/events").name
    up = c.generate_upload_url(request={"parent": f"projects/{project}/locations/us-central1"})
    requests.put(up.upload_url, data=zipped({"index.js": NODE}))
    out = tmp_path / "seen.txt"
    fn = c.create_function(parent=f"projects/{project}/locations/us-central1", function_id="listener", function={
        "build_config": {"runtime": "nodejs22", "entry_point": "onMessage", "source": {"storage_source": up.storage_source}},
        "service_config": {"environment_variables": {"OUT": str(out)}},
        "event_trigger": {"pubsub_topic": topic, "event_type": "google.cloud.pubsub.topic.v1.messagePublished"},
    }).result()
    assert fn.event_trigger.pubsub_topic == topic
    pub.publish(topic, b"one").result()
    pub.publish(topic, b"two").result()
    deadline = time.time() + 15
    while time.time() < deadline and not (out.exists() and len(out.read_text().split()) == 2):
        time.sleep(0.2)
    assert sorted(out.read_text().split()) == ["one", "two"]
