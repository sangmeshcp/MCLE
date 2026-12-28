"""Function containers (RFC 0009). The first tests use a stand-in container CLI and run on
Linux without Docker. The `real_` tests need a container engine and run only where
MCLE_TEST_SIDECARS names its CLI (the `sidecars` CI job)."""

import base64
import io
import json
import os
import shutil
import subprocess
import sys
import time
import urllib.parse
import urllib.request
import uuid
import zipfile

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError
from conftest import ROOT, start
from test_oci_functions import COMP, M, _oci_clients

FAKE = os.path.join(ROOT, "crates", "mcle-runtime", "tests", "fake_cli.py")
REAL = os.environ.get("MCLE_TEST_SIDECARS")
ROLE = "arn:aws:iam::000000000000:role/r"

linux = pytest.mark.skipif(sys.platform != "linux", reason="the stand-in CLI reads /proc")
real = pytest.mark.skipif(not REAL, reason="set MCLE_TEST_SIDECARS to a container CLI")


def client(service, url):
    return boto3.client(service, endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id="test", aws_secret_access_key="test",
                        config=Config(retries={"max_attempts": 1}, read_timeout=400,
                                      s3={"addressing_style": "path"}))


def registry_of(url):
    with urllib.request.urlopen(f"{url}/_mcle/info") as r:
        return f"127.0.0.1:{json.load(r)['ports']['registry']}"


@pytest.fixture
def fake(tmp_path):
    """An emulator using the stand-in CLI: `(url, calls)`; stopping it is up to the test."""
    cli = tmp_path / "docker"
    shutil.copy(FAKE, cli)
    cli.chmod(0o755)
    server = start({"MCLE_SIDECARS": str(cli)})
    url = next(server)

    def calls():
        log = tmp_path / "calls.jsonl"
        return [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []

    yield url, calls, server
    next(server, None)


def commands(calls):
    return [" ".join(c["argv"]) for c in calls() if "argv" in c]


def image_function(lam, uri, name):
    lam.create_function(FunctionName=name, Role=ROLE, PackageType="Image", Code={"ImageUri": uri},
                        Timeout=30, MemorySize=512)


@linux
def test_lambda_image_function_runs_and_reaches_the_emulator(fake):
    url, calls, server = fake
    registry = registry_of(url)
    name = f"img-{uuid.uuid4().hex[:8]}"
    lam, s3 = client("lambda", url), client("s3", url)
    s3.create_bucket(Bucket=name)
    image_function(lam, f"123456789012.dkr.ecr.us-east-1.amazonaws.com/{name}:1", name)
    put = urllib.parse.urlsplit(s3.generate_presigned_url(
        "put_object", Params={"Bucket": name, "Key": "from-function"}))
    event = {"fetch": f"{put.path}?{put.query}", "method": "PUT", "data": "written"}
    out = lam.invoke(FunctionName=name, Payload=json.dumps(event))
    body = json.loads(out["Payload"].read())
    assert "FunctionError" not in out and body["status"] == 200, body
    assert s3.get_object(Bucket=name, Key="from-function")["Body"].read() == b"written"

    lines = commands(calls)
    port = registry.split(":")[1]
    assert f"pull 127.0.0.1:{port}/{name}:1" in lines, lines
    [run] = [line for line in lines if line.startswith("run ")]
    assert "--cap-drop=ALL" in run and "--memory=512m" in run and "test" not in run.split(), run
    pull = next(c["pull_config"] for c in calls() if "pull_config" in c)
    assert list(pull["auths"]) == [f"127.0.0.1:{port}"]

    def removals():
        return [line for line in commands(calls) if line.startswith("rm -f -v c")]

    def wait_removals(n):
        deadline = time.time() + 10
        while len(removals()) < n:
            assert time.time() < deadline, commands(calls)
            time.sleep(0.05)

    lam.delete_function(FunctionName=name)
    wait_removals(1)
    # Reset removes them too.
    image_function(lam, f"{registry}/{name}:1", name)
    lam.invoke(FunctionName=name)
    urllib.request.urlopen(urllib.request.Request(f"{url}/_mcle/reset", method="POST"))
    wait_removals(2)
    # SIGTERM is what `mcle stop` sends.
    image_function(lam, f"{registry}/{name}:1", name)
    lam.invoke(FunctionName=name)
    next(server, None)
    wait_removals(3)
    lines = commands(calls)
    assert any(line.startswith("network rm mcle-fn-") for line in lines), lines


def test_lambda_image_function_without_sidecars_names_the_flag(mcle):
    lam = client("lambda", mcle)
    name = f"img-off-{uuid.uuid4().hex[:8]}"
    image_function(lam, "123456789012.dkr.ecr.us-east-1.amazonaws.com/app:1", name)
    with pytest.raises(ClientError) as e:
        lam.invoke(FunctionName=name)
    assert e.value.response["ResponseMetadata"]["HTTPStatusCode"] == 501
    assert "--sidecars" in e.value.response["Error"]["Message"]
    lam.delete_function(FunctionName=name)


def oci_image_function(url, tmp_path, image):
    mgmt, invoke = _oci_clients(url, tmp_path)
    app = mgmt.create_application(M.CreateApplicationDetails(
        compartment_id=COMP, display_name=f"app-{uuid.uuid4().hex[:8]}", subnet_ids=[],
        config={"GREETING": "hello"})).data
    if hasattr(M, "CreateContainerImageFunctionSourceDetails"):
        source = {"source_details": M.CreateContainerImageFunctionSourceDetails(image=image)}
    else:
        source = {"image": image}
    fn = mgmt.create_function(M.CreateFunctionDetails(
        application_id=app.id, display_name="img", memory_in_mbs=128, **source)).data
    return lambda body: invoke.invoke_function(fn.id, invoke_function_body=body)


@linux
def test_oci_image_function_is_called_over_the_fn_contract(fake, tmp_path):
    url, calls, _ = fake
    call = oci_image_function(url, tmp_path, "iad.ocir.io/ns/app:1")
    out = json.loads(call(b"payload").data.content)
    assert (out["path"], out["body"]) == ("/call", "payload")
    assert out["env"]["GREETING"] == "hello" and out["env"]["FN_FORMAT"] == "http-stream"
    port = registry_of(url).split(":")[1]
    assert f"pull 127.0.0.1:{port}/ns/app:1" in commands(calls)


def push_manifest(registry, repo, tag):
    """A minimal image, pushed with an anonymous token."""
    with urllib.request.urlopen(f"http://{registry}/token") as r:
        auth = {"Authorization": f"Bearer {json.load(r)['token']}"}

    def send(path, method, data=None, headers=None):
        url = urllib.parse.urljoin(f"http://{registry}", path)
        req = urllib.request.Request(url, data=data, method=method,
                                     headers={**auth, **(headers or {})})
        return urllib.request.urlopen(req)

    import hashlib
    config = b"{}"
    digest = "sha256:" + hashlib.sha256(config).hexdigest()
    with send(f"/v2/{repo}/blobs/uploads/", "POST") as r:
        location = r.headers["location"]
    send(f"{location}?digest={digest}", "PUT", config, {"Content-Type": "application/octet-stream"})
    kind = "application/vnd.oci.image.manifest.v1+json"
    manifest = {"schemaVersion": 2, "mediaType": kind, "layers": [],
                "config": {"mediaType": "application/vnd.oci.image.config.v1+json",
                           "digest": digest, "size": len(config)}}
    send(f"/v2/{repo}/manifests/{tag}", "PUT", json.dumps(manifest).encode(), {"Content-Type": kind})


def test_oci_pushed_image_without_sidecars_names_the_flag(mcle, tmp_path):
    repo = f"ns/pushed-{uuid.uuid4().hex[:8]}"
    push_manifest(registry_of(mcle), repo, "1")
    call = oci_image_function(mcle, tmp_path, f"iad.ocir.io/{repo}:1")
    with pytest.raises(Exception) as e:
        call(b"x")
    assert e.value.status == 501 and "--sidecars" in e.value.message


# --- real container engines ---------------------------------------------------------------

LABELLED = ["ps", "-aq", "--filter", "label=mcle.sidecar=1"]


def engine(*args, **kw):
    out = subprocess.run([REAL, *args], capture_output=True, text=True, **kw)
    assert out.returncode == 0, f"{args[0]}: {out.stderr}"
    return out.stdout


def hub_image(name, tag):
    # AWS's own copies on Docker Hub: public.ecr.aws limits anonymous pulls from shared CI runners.
    return f"docker.io/amazon/aws-lambda-{name}:{tag}"


RUNTIME_IMAGES = {
    f"MCLE_RUNTIME_IMAGE_{variable}": hub_image(name, tag)
    for variable, name, tag in [("JAVA21", "java", "21"), ("RUBY3_3", "ruby", "3.3"),
                                ("DOTNET8", "dotnet", "8"), ("PROVIDED_AL2023", "provided", "al2023")]
}


@pytest.fixture(scope="module")
def containers():
    server = start({"MCLE_SIDECARS": REAL, "MCLE_SIDECAR_TIMEOUT": "120", **RUNTIME_IMAGES})
    url = next(server)
    yield url
    next(server, None)
    assert engine(*LABELLED) == "", "containers were left behind"
    assert engine("network", "ls", "-q", "--filter", "label=mcle.sidecar=1") == ""


def build_and_push(tmp_path, registry, repo, files):
    for name, content in files.items():
        (tmp_path / name).write_text(content)
    ref = f"{registry}/{repo}:1"
    engine("build", "-t", ref, str(tmp_path))
    with urllib.request.urlopen(f"http://{registry}/token") as r:
        token = json.load(r)["token"]
    engine("login", "-u", token, "--password-stdin", registry, input=token)
    engine("push", ref)
    engine("rmi", ref)
    return ref


def invoke(lam, name, event):
    out = lam.invoke(FunctionName=name, Payload=json.dumps(event), LogType="Tail")
    body = json.loads(out["Payload"].read())
    log = base64.b64decode(out.get("LogResult", "")).decode("utf-8", "replace")
    assert "FunctionError" not in out, f"{body}\n{log}"
    return body


IMAGE_APP = """
import socket, boto3

def handler(event, context):
    s3 = boto3.client("s3", config=boto3.session.Config(s3={"addressing_style": "path"}))
    s3.put_object(Bucket=event["bucket"], Key="from-function", Body=b"written")
    try:
        socket.create_connection(("1.1.1.1", 443), timeout=3).close()
        return {"internet": True}
    except OSError:
        return {"internet": False}
"""


@real
def test_real_image_function_writes_to_s3_and_has_no_internet(containers, tmp_path):
    name = f"img-{uuid.uuid4().hex[:8]}"
    ref = build_and_push(tmp_path, registry_of(containers), name, {
        "app.py": IMAGE_APP,
        "Dockerfile": f"FROM {hub_image('python', '3.13')}\n"
                      'COPY app.py ${LAMBDA_TASK_ROOT}\nCMD ["app.handler"]\n',
    })
    lam, s3 = client("lambda", containers), client("s3", containers)
    s3.create_bucket(Bucket=name)
    image_function(lam, ref, name)
    assert invoke(lam, name, {"bucket": name}) == {"internet": False}
    assert s3.get_object(Bucket=name, Key="from-function")["Body"].read() == b"written"
    lam.delete_function(FunctionName=name)


def zip_function(lam, runtime, handler, files):
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w") as z:
        for name, content in files.items():
            info = zipfile.ZipInfo(name)
            info.external_attr = 0o100755 << 16
            z.writestr(info, content)
    name = f"zip-{uuid.uuid4().hex[:8]}"
    lam.create_function(FunctionName=name, Role=ROLE, Runtime=runtime, Handler=handler,
                        Code={"ZipFile": out.getvalue()}, Timeout=60, MemorySize=512)
    return name


@real
def test_real_java_zip(containers, tmp_path):
    if not shutil.which("javac"):
        pytest.skip("javac not installed")
    (tmp_path / "Hello.java").write_text(
        "public class Hello { public String handle(String name) { return \"hi \" + name; } }")
    subprocess.run(["javac", "--release", "21", "Hello.java"], cwd=tmp_path, check=True)
    lam = client("lambda", containers)
    name = zip_function(lam, "java21", "Hello::handle",
                        {"Hello.class": (tmp_path / "Hello.class").read_bytes()})
    assert invoke(lam, name, "java") == "hi java"


@real
def test_real_ruby_zip(containers):
    lam = client("lambda", containers)
    name = zip_function(lam, "ruby3.3", "f.handler",
                        {"f.rb": "def handler(event:, context:)\n  \"hi #{event}\"\nend\n"})
    assert invoke(lam, name, "ruby") == "hi ruby"


BOOTSTRAP = """#!/bin/sh
while true; do
  headers=/tmp/h
  event=$(curl -sS -D $headers "http://$AWS_LAMBDA_RUNTIME_API/2018-06-01/runtime/invocation/next")
  id=$(grep -i lambda-runtime-aws-request-id $headers | tr -d '\\r' | cut -d' ' -f2)
  curl -sS -d "$event" "http://$AWS_LAMBDA_RUNTIME_API/2018-06-01/runtime/invocation/$id/response"
done
"""


@real
def test_real_provided_zip(containers):
    # `provided` runs on the host where it can, so this instance forces containers.
    server = start({"MCLE_SIDECARS": REAL, "MCLE_FUNCTIONS": "container", "MCLE_SIDECAR_TIMEOUT": "120",
                    **RUNTIME_IMAGES})
    try:
        lam = client("lambda", next(server))
        name = zip_function(lam, "provided.al2023", "x", {"bootstrap": BOOTSTRAP})
        assert invoke(lam, name, {"a": 1}) == {"a": 1}
    finally:
        next(server, None)


@real
def test_real_dotnet_zip(containers, tmp_path):
    if not shutil.which("dotnet"):
        pytest.skip("dotnet not installed")
    (tmp_path / "f.csproj").write_text(
        '<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>net8.0</TargetFramework>'
        "<GenerateRuntimeConfigurationFiles>true</GenerateRuntimeConfigurationFiles>"
        # As AWS's templates do: its runtime loads this assembly from the function's own files.
        '</PropertyGroup><ItemGroup><PackageReference Include="Amazon.Lambda.Core" Version="3.*" />'
        "</ItemGroup></Project>")
    (tmp_path / "F.cs").write_text(
        "public class F { public System.IO.Stream Echo(System.IO.Stream s) => s; }")
    subprocess.run(["dotnet", "publish", "-c", "Release", "-o", "out"], cwd=tmp_path, check=True)
    lam = client("lambda", containers)
    files = {p.name: p.read_bytes() for p in (tmp_path / "out").iterdir() if p.is_file()}
    name = zip_function(lam, "dotnet8", "f::F::Echo", files)
    assert invoke(lam, name, {"a": 1}) == {"a": 1}


FUNC = """
import io, os
from fdk import response

def handler(ctx, data: io.BytesIO = None):
    body = data.getvalue().decode()
    return response.Response(ctx, response_data=os.environ["GREETING"] + " " + body)
"""


@real
def test_real_oci_fdk_image(containers, tmp_path):
    repo = f"ns/fn-{uuid.uuid4().hex[:8]}"
    ref = build_and_push(tmp_path, registry_of(containers), repo, {
        "func.py": FUNC,
        "Dockerfile": "FROM fnproject/python:3.12\nWORKDIR /function\n"
                      "RUN pip3 install --no-cache-dir --target /python fdk\n"
                      "COPY func.py /function/\nENV PYTHONPATH=/function:/python\n"
                      'ENTRYPOINT ["/python/bin/fdk", "/function/func.py", "handler"]\n',
    })
    call = oci_image_function(containers, tmp_path, ref)
    assert call(b"fdk").data.content == b"hello fdk"
