# verifies(L2): aws/ecr: CreateRepository, DescribeRepositories, DeleteRepository, GetAuthorizationToken
# verifies(L2): aws/ecr: DescribeImages, ListImages, BatchGetImage, BatchDeleteImage, PutImage
# verifies(L2): aws/ecr: BatchCheckLayerAvailability, InitiateLayerUpload, UploadLayerPart, CompleteLayerUpload, GetDownloadUrlForLayer
import base64
import hashlib
import json
import os
import urllib.error
import urllib.request

import boto3
import oras.client
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def ecr(sandbox):
    url, sb = sandbox
    return boto3.client("ecr", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="test")


@pytest.fixture(scope="module")
def registry(mcle):
    port = json.load(urllib.request.urlopen(f"{mcle}/_mcle/info"))["ports"]["registry"]
    return f"localhost:{port}"


def authed(url, **kw):
    """A request carrying an anonymous token from the registry's token endpoint."""
    base = url.split("/v2/")[0]
    token = json.load(urllib.request.urlopen(f"{base}/token?service=mcle"))["token"]
    return urllib.request.Request(url, headers={"Authorization": f"Bearer {token}", **kw.pop("headers", {})}, **kw)


def code(e):
    return e.value.response["Error"]["Code"]


def oras_login(ecr, registry):
    token = ecr.get_authorization_token()["authorizationData"][0]
    user, password = base64.b64decode(token["authorizationToken"]).decode().split(":", 1)
    c = oras.client.OrasClient(hostname=registry, insecure=True)
    c.login(username=user, password=password, hostname=registry)
    return c, token


def test_oras_push_pull_catalog_and_referrers(registry, tmp_path):
    c = oras.client.OrasClient(hostname=registry, insecure=True)
    f = tmp_path / "hello.txt"
    f.write_text("hello")
    os.chdir(tmp_path)
    assert c.push(target=f"{registry}/plain/app:v1", files=["hello.txt"]).status_code == 201
    assert c.get_tags(f"{registry}/plain/app") == ["v1"]
    out = tmp_path / "out"
    c.pull(target=f"{registry}/plain/app:v1", outdir=str(out))
    assert (out / "hello.txt").read_text() == "hello"
    with pytest.raises(urllib.error.HTTPError) as e:
        urllib.request.urlopen(f"http://{registry}/v2/_catalog")
    assert e.value.code == 401
    assert e.value.headers["WWW-Authenticate"].startswith(f'Bearer realm="http://{registry}/token"')
    catalog = json.load(urllib.request.urlopen(authed(f"http://{registry}/v2/_catalog")))
    assert "plain/app" in catalog["repositories"]

    head = authed(f"http://{registry}/v2/plain/app/manifests/v1", method="HEAD")
    digest = urllib.request.urlopen(head).headers["Docker-Content-Digest"]
    empty = b"{}"
    empty_digest = "sha256:" + hashlib.sha256(empty).hexdigest()
    req = authed(f"http://{registry}/v2/plain/app/blobs/uploads/?digest={empty_digest}", data=empty, method="POST")
    assert urllib.request.urlopen(req).status == 201
    sig = json.dumps({"schemaVersion": 2, "mediaType": "application/vnd.oci.image.manifest.v1+json",
                      "artifactType": "application/vnd.example.signature",
                      "config": {"mediaType": "application/vnd.oci.empty.v1+json", "digest": empty_digest,
                                 "size": 2},
                      "layers": [],
                      "subject": {"mediaType": "application/vnd.oci.image.manifest.v1+json", "digest": digest,
                                  "size": 1}}).encode()
    sig_digest = "sha256:" + hashlib.sha256(sig).hexdigest()
    req = authed(f"http://{registry}/v2/plain/app/manifests/{sig_digest}", data=sig, method="PUT",
                 headers={"Content-Type": "application/vnd.oci.image.manifest.v1+json"})
    resp = urllib.request.urlopen(req)
    assert resp.headers["OCI-Subject"] == digest
    refs = json.load(urllib.request.urlopen(authed(f"http://{registry}/v2/plain/app/referrers/{digest}")))
    assert [m["digest"] for m in refs["manifests"]] == [sig_digest]
    assert refs["manifests"][0]["artifactType"] == "application/vnd.example.signature"


def test_ecr_images_pushed_through_the_registry(ecr, registry, tmp_path):
    repo = ecr.create_repository(repositoryName="web")["repository"]
    assert repo["repositoryUri"] == f"{registry}/web"
    c, token = oras_login(ecr, registry)
    assert token["proxyEndpoint"] == f"http://{registry}"
    os.chdir(tmp_path)
    (tmp_path / "app.bin").write_bytes(b"binary")
    c.push(target=f"{repo['repositoryUri']}:v1", files=["app.bin"])

    ids = ecr.list_images(repositoryName="web")["imageIds"]
    assert [i["imageTag"] for i in ids] == ["v1"]
    digest = ids[0]["imageDigest"]
    detail = ecr.describe_images(repositoryName="web")["imageDetails"][0]
    assert detail["imageDigest"] == digest
    assert detail["imageTags"] == ["v1"]
    assert detail["imageSizeInBytes"] > 0
    assert detail["imageManifestMediaType"] == "application/vnd.oci.image.manifest.v1+json"

    got = ecr.batch_get_image(repositoryName="web", imageIds=[{"imageTag": "v1"}, {"imageTag": "nope"}])
    manifest = got["images"][0]["imageManifest"]
    assert got["images"][0]["imageId"]["imageDigest"] == digest
    assert [f["failureCode"] for f in got["failures"]] == ["ImageNotFound"]

    ecr.put_image(repositoryName="web", imageManifest=manifest, imageTag="latest",
                  imageManifestMediaType="application/vnd.oci.image.manifest.v1+json")
    assert c.get_tags(f"{registry}/web") == ["latest", "v1"]
    with pytest.raises(ClientError) as e:
        ecr.put_image(repositoryName="web", imageManifest=manifest, imageTag="latest")
    assert code(e) == "ImageAlreadyExistsException"

    layers = [l["digest"] for l in json.loads(manifest)["layers"]]
    avail = ecr.batch_check_layer_availability(repositoryName="web",
                                               layerDigests=layers + ["sha256:" + "0" * 64])["layers"]
    assert [l["layerAvailability"] for l in avail] == ["AVAILABLE", "UNAVAILABLE"]
    url = ecr.get_download_url_for_layer(repositoryName="web", layerDigest=layers[0])["downloadUrl"]
    assert urllib.request.urlopen(url).read() == b"binary"

    with pytest.raises(ClientError) as e:
        ecr.delete_repository(repositoryName="web")
    assert code(e) == "RepositoryNotEmptyException"
    deleted = ecr.batch_delete_image(repositoryName="web", imageIds=[{"imageTag": "latest"}])
    assert deleted["imageIds"] == [{"imageDigest": digest, "imageTag": "latest"}]
    assert c.get_tags(f"{registry}/web") == ["v1"]
    ecr.batch_delete_image(repositoryName="web", imageIds=[{"imageDigest": digest}])
    assert ecr.describe_images(repositoryName="web")["imageDetails"] == []
    ecr.delete_repository(repositoryName="web")
    with pytest.raises(ClientError) as e:
        ecr.list_images(repositoryName="web")
    assert code(e) == "RepositoryNotFoundException"


def test_ecr_layer_upload_api(ecr):
    ecr.create_repository(repositoryName="api")
    layer = os.urandom(3000)
    digest = "sha256:" + hashlib.sha256(layer).hexdigest()
    up = ecr.initiate_layer_upload(repositoryName="api")
    part = ecr.upload_layer_part(repositoryName="api", uploadId=up["uploadId"], partFirstByte=0,
                                 partLastByte=999, layerPartBlob=layer[:1000])
    assert part["lastByteReceived"] == 999
    ecr.upload_layer_part(repositoryName="api", uploadId=up["uploadId"], partFirstByte=1000,
                          partLastByte=2999, layerPartBlob=layer[1000:])
    done = ecr.complete_layer_upload(repositoryName="api", uploadId=up["uploadId"], layerDigests=[digest])
    assert done["layerDigest"] == digest
    config = b'{"architecture":"amd64","os":"linux"}'
    cfg_up = ecr.initiate_layer_upload(repositoryName="api")["uploadId"]
    ecr.upload_layer_part(repositoryName="api", uploadId=cfg_up, partFirstByte=0,
                          partLastByte=len(config) - 1, layerPartBlob=config)
    cfg_digest = "sha256:" + hashlib.sha256(config).hexdigest()
    ecr.complete_layer_upload(repositoryName="api", uploadId=cfg_up, layerDigests=[cfg_digest])
    manifest = json.dumps({
        "schemaVersion": 2, "mediaType": "application/vnd.docker.distribution.manifest.v2+json",
        "config": {"mediaType": "application/vnd.docker.container.image.v1+json", "size": len(config),
                   "digest": cfg_digest},
        "layers": [{"mediaType": "application/vnd.docker.image.rootfs.diff.tar.gzip", "size": len(layer),
                    "digest": digest}]})
    img = ecr.put_image(repositoryName="api", imageManifest=manifest, imageTag="v2")["image"]
    assert img["imageManifestMediaType"] == "application/vnd.docker.distribution.manifest.v2+json"
    size = ecr.describe_images(repositoryName="api", imageIds=[{"imageTag": "v2"}])["imageDetails"][0]
    assert size["imageSizeInBytes"] == len(layer) + len(config)
    with pytest.raises(ClientError) as e:
        bad = json.loads(manifest)
        bad["layers"][0]["digest"] = "sha256:" + "1" * 64
        ecr.put_image(repositoryName="api", imageManifest=json.dumps(bad), imageTag="v3")
    assert code(e) == "LayersNotFoundException"
    ecr.delete_repository(repositoryName="api", force=True)
