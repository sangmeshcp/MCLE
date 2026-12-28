# verifies(L2): aws/ecr: CreateRepository, DescribeRepositories, DeleteRepository, GetAuthorizationToken
# verifies(L2): aws/ecr: DescribeImages, ListImages, BatchGetImage, BatchDeleteImage, PutImage
# verifies(L2): gcp/artifactregistry: projects.locations.repositories.dockerImages.list, projects.locations.repositories.dockerImages.get, projects.locations.repositories.packages.list, projects.locations.repositories.packages.get, projects.locations.repositories.packages.delete
# verifies(L2): gcp/artifactregistry: projects.locations.repositories.packages.versions.list, projects.locations.repositories.packages.versions.get, projects.locations.repositories.packages.versions.delete
# verifies(L2): gcp/artifactregistry: projects.locations.repositories.packages.tags.list, projects.locations.repositories.packages.tags.get, projects.locations.repositories.packages.tags.create, projects.locations.repositories.packages.tags.patch, projects.locations.repositories.packages.tags.delete
# verifies(L2): gcp/artifactregistry: projects.locations.repositories.packages.patch, projects.locations.repositories.packages.versions.patch, projects.locations.repositories.packages.versions.batchDelete
# verifies(L2): oci/artifacts: CreateContainerRepository, GetContainerRepository, ListContainerRepositories, DeleteContainerRepository
# verifies(L2): oci/artifacts: ListContainerImages, GetContainerImage, DeleteContainerImage, RemoveContainerVersion
# verifies(L2): ibm/containerregistry: list_images, list_image_digests, tag_image, delete_image, inspect_image, get_image_manifest, delete_image_tag
# verifies(L2): aws/ecr: BatchCheckLayerAvailability, InitiateLayerUpload, UploadLayerPart, CompleteLayerUpload, GetDownloadUrlForLayer
import base64
import hashlib
import json
import os
import shutil
import subprocess
import urllib.error
import urllib.request

import boto3
import oci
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


def oras_login(ecr, registry, tmp_path):
    token = ecr.get_authorization_token()["authorizationData"][0]
    user, password = base64.b64decode(token["authorizationToken"]).decode().split(":", 1)
    c = oras.client.OrasClient(hostname=registry, insecure=True)
    c.login(username=user, password=password, hostname=registry,
            config_path=str(tmp_path / "docker.json"))
    return c, token


@pytest.mark.skipif(not shutil.which("curl"), reason="needs curl for HTTP/2")
def test_http2_clients_are_sent_to_this_registry_for_a_token(registry):
    # Docker tries TLS first and then speaks HTTP/2, which has no Host header. It does not
    # accept MCLE's certificate for the token, so a registry on this machine names plain HTTP.
    out = subprocess.run(["curl", "-sik", "--noproxy", "*", "--http2", f"https://{registry}/v2/"],
                         check=True, capture_output=True, text=True).stdout
    assert out.startswith("HTTP/2 401"), out
    assert f'realm="http://{registry}/token",service="{registry}"' in out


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
    c, token = oras_login(ecr, registry, tmp_path)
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


def push(registry, repo, tag, files, tmp_path):
    c = oras.client.OrasClient(hostname=registry, insecure=True)
    os.chdir(tmp_path)
    for name, data in files.items():
        (tmp_path / name).write_bytes(data)
    c.push(target=f"{registry}/{repo}:{tag}", files=list(files))
    return c


def test_artifact_registry_docker_images(mcle, registry, tmp_path):
    from google.api_core import exceptions as ex
    from google.api_core.client_options import ClientOptions
    from google.auth.credentials import AnonymousCredentials
    from google.cloud import artifactregistry_v1 as ar

    c = ar.ArtifactRegistryClient(transport="rest", credentials=AnonymousCredentials(),
                                  client_options=ClientOptions(api_endpoint=mcle))
    parent = "projects/p1/locations/us-central1"
    c.create_repository(parent=parent, repository_id="images",
                        repository=ar.Repository(format_=ar.Repository.Format.DOCKER)).result()
    repo = c.get_repository(name=f"{parent}/repositories/images")
    assert repo.registry_uri == f"{registry}/p1/images"
    push(registry, "p1/images/web/api", "v1", {"a.txt": b"one"}, tmp_path)
    push(registry, "p1/images/worker", "v1", {"b.txt": b"two"}, tmp_path)

    imgs = list(c.list_docker_images(parent=repo.name))
    assert sorted(i.uri.split("@")[0] for i in imgs) == [f"{registry}/p1/images/web/api",
                                                         f"{registry}/p1/images/worker"]
    web = next(i for i in imgs if "web" in i.uri)
    assert list(web.tags) == ["v1"]
    assert web.image_size_bytes > 0
    assert c.get_docker_image(name=web.name).uri == web.uri

    pkgs = sorted(p.name for p in c.list_packages(parent=repo.name))
    assert pkgs == [f"{repo.name}/packages/web%2Fapi", f"{repo.name}/packages/worker"]
    pkg = pkgs[0]
    versions = list(c.list_versions(parent=pkg))
    digest = web.uri.split("@")[1]
    assert [v.name for v in versions] == [f"{pkg}/versions/{digest}"]
    c.create_tag(parent=pkg, tag_id="stable", tag=ar.Tag(version=versions[0].name))
    assert sorted(t.name.rsplit("/", 1)[1] for t in c.list_tags(parent=pkg)) == ["stable", "v1"]
    assert c.get_tag(name=f"{pkg}/tags/stable").version == versions[0].name
    c.update_tag(tag=ar.Tag(name=f"{pkg}/tags/stable", version=versions[0].name), update_mask={"paths": ["version"]})
    c.delete_tag(name=f"{pkg}/tags/stable")
    notes = {"paths": ["annotations"]}
    c.update_package(package={"name": pkg, "annotations": {"team": "a"}}, update_mask=notes)
    c.update_version(version={"name": versions[0].name, "annotations": {"sbom": "s"}}, update_mask=notes)
    assert dict(c.get_package(name=pkg).annotations) == {"team": "a"}
    assert dict(c.get_version(name=versions[0].name).annotations) == {"sbom": "s"}
    with pytest.raises(ex.NotFound):
        c.batch_delete_versions(parent=pkg, names=[f"{pkg}/versions/sha256:0"]).result()
    c.batch_delete_versions(request={"parent": pkg, "names": [versions[0].name], "validate_only": True}).result()
    with pytest.raises(ex.Conflict):
        c.delete_version(name=versions[0].name).result()
    c.delete_version(request=ar.DeleteVersionRequest(name=versions[0].name, force=True)).result()
    assert list(c.list_versions(parent=pkg)) == []
    push(registry, "p1/images/web/api", "v2", {"d.txt": b"four"}, tmp_path)
    c.batch_delete_versions(parent=pkg, names=[v.name for v in c.list_versions(parent=pkg)]).result()
    assert list(c.list_versions(parent=pkg)) == []
    c.delete_package(name=f"{repo.name}/packages/worker").result()
    with pytest.raises(ex.NotFound):
        c.get_package(name=f"{repo.name}/packages/worker")
    with pytest.raises(ex.NotFound):
        list(c.list_docker_images(parent=f"{parent}/repositories/missing"))


def test_acr_data_plane(mcle, registry, tmp_path):
    from azure.containerregistry import ContainerRegistryClient
    from azure.core.exceptions import ResourceNotFoundError

    ca = tmp_path / "ca.pem"
    ca.write_bytes(urllib.request.urlopen(f"{mcle}/_mcle/ca.pem").read())
    push(registry, "acr/app", "v1", {"c.txt": b"three"}, tmp_path)
    c = ContainerRegistryClient(f"https://{registry}", audience="https://management.azure.com",
                                connection_verify=str(ca))
    assert "acr/app" in list(c.list_repository_names())
    props = c.get_repository_properties("acr/app")
    assert (props.tag_count, props.manifest_count) == (1, 1)
    tag = c.get_tag_properties("acr/app", "v1")
    manifests = list(c.list_manifest_properties("acr/app"))
    assert [m.digest for m in manifests] == [tag.digest]
    assert manifests[0].tags == ["v1"]

    c.update_tag_properties("acr/app", "v1", can_write=False)
    assert c.get_tag_properties("acr/app", "v1").can_write is False
    c.update_manifest_properties("acr/app", tag.digest, can_delete=False)
    assert c.get_manifest_properties("acr/app", tag.digest).can_delete is False

    got = c.get_manifest("acr/app", "v1")
    assert got.digest == tag.digest
    with open(tmp_path / "blob.bin", "wb") as f:
        f.write(b"payload")
    with open(tmp_path / "blob.bin", "rb") as f:
        digest, size = c.upload_blob("acr/app", f)
    assert size == 7
    assert b"".join(c.download_blob("acr/app", digest)) == b"payload"
    c.set_manifest("acr/app", got.manifest, tag="v2")
    assert sorted(t.name for t in c.list_tag_properties("acr/app")) == ["v1", "v2"]
    c.delete_tag("acr/app", "v2")
    c.delete_repository("acr/app")
    with pytest.raises(ResourceNotFoundError):
        c.get_repository_properties("acr/app")


def test_oci_container_images(mcle, registry, tmp_path):
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric import rsa

    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    fp = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
    cfg = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
           "fingerprint": fp, "key_file": str(key_file)}
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], fp, str(key_file))
    c = oci.artifacts.ArtifactsClient(cfg, signer=signer, service_endpoint=mcle)
    comp = "ocid1.compartment.oc1..reg"
    repo = c.create_container_repository(oci.artifacts.models.CreateContainerRepositoryDetails(
        compartment_id=comp, display_name="team/web")).data
    assert repo.namespace == "mcle"
    push(registry, "mcle/team/web", "v1", {"a.txt": b"one"}, tmp_path)
    push(registry, "mcle/team/web", "v2", {"b.txt": b"two"}, tmp_path)

    repos = c.list_container_repositories(compartment_id=comp).data
    assert (repos.repository_count, repos.image_count) == (1, 2)
    assert c.get_container_repository(repo.id).data.image_count == 2
    imgs = c.list_container_images(compartment_id=comp, repository_name="team/web").data.items
    assert sorted(i.display_name for i in imgs) == ["team/web:v1", "team/web:v2"]
    v1 = next(i for i in imgs if i.version == "v1")
    img = c.get_container_image(v1.id).data
    assert img.digest == v1.digest and [v.version for v in img.versions] == ["v1"]
    assert len(img.layers) == 1 and img.layers[0].size_in_bytes == 3
    assert [i.version for i in c.list_container_images(compartment_id=comp, version="v2").data.items] == ["v2"]

    c.remove_container_version(v1.id, oci.artifacts.models.RemoveContainerVersionDetails(version="v1"))
    assert c.get_container_image(v1.id).data.versions == []
    c.delete_container_image(v1.id)
    with pytest.raises(oci.exceptions.ServiceError) as e:
        c.get_container_image(v1.id)
    assert e.value.status == 404
    assert len(c.list_container_images(compartment_id=comp).data.items) == 1
    c.delete_container_repository(repo.id)
    assert "mcle/team/web" not in json.load(urllib.request.urlopen(authed(f"http://{registry}/v2/_catalog")))["repositories"]


def test_ibm_container_registry_images(mcle, registry, tmp_path):
    from ibm_cloud_sdk_core import ApiException
    from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
    from ibm_container_registry.container_registry_v1 import ContainerRegistryV1

    c = ContainerRegistryV1(authenticator=IAMAuthenticator("any-api-key", url=mcle), account="acct")
    c.set_service_url(mcle)
    c.set_default_headers({"Host": "us.icr.io"})
    c.create_namespace(name="icrimages")
    push(registry, "icrimages/app", "1.0", {"a.txt": b"one"}, tmp_path)
    push(registry, "elsewhere/app", "1.0", {"a.txt": b"one"}, tmp_path)

    imgs = c.list_images().get_result()
    assert [i["RepoTags"] for i in imgs] == [["us.icr.io/icrimages/app:1.0"]]
    digest = imgs[0]["Id"]
    c.tag_image(fromimage="us.icr.io/icrimages/app:1.0", toimage="us.icr.io/icrimages/app:stable")
    c.tag_image(fromimage="us.icr.io/icrimages/app:1.0", toimage="us.icr.io/icrimages/copy:1.0")
    assert sorted(t for i in c.list_images(namespace="icrimages").get_result() for t in i["RepoTags"]) == [
        "us.icr.io/icrimages/app:1.0", "us.icr.io/icrimages/app:stable", "us.icr.io/icrimages/copy:1.0"]
    digests = c.list_image_digests(repositories=["us.icr.io/icrimages/app"]).get_result()
    assert [d["id"] for d in digests] == [digest]
    assert sorted(digests[0]["repoTags"]["us.icr.io/icrimages/app"]) == ["1.0", "stable"]

    assert c.inspect_image(image="us.icr.io/icrimages/app:1.0").get_result()["Size"] == 3
    assert c.get_image_manifest(image="us.icr.io/icrimages/app:stable").get_result()["layers"][0]["size"] == 3
    assert c.delete_image_tag(image="us.icr.io/icrimages/app:stable").get_result()["Untagged"] == "us.icr.io/icrimages/app:stable"
    res = c.delete_image(image="us.icr.io/icrimages/app:1.0").get_result()
    assert res["Untagged"] == f"us.icr.io/icrimages/app@{digest}"
    with pytest.raises(ApiException) as e:
        c.inspect_image(image="us.icr.io/icrimages/app:1.0")
    assert e.value.code == 404
    with pytest.raises(ApiException) as e:
        c.inspect_image(image="us.icr.io/elsewhere/app:1.0")
    assert e.value.code == 404
    c.delete_namespace(name="icrimages")
    assert "icrimages/copy" not in json.load(urllib.request.urlopen(authed(f"http://{registry}/v2/_catalog")))["repositories"]
