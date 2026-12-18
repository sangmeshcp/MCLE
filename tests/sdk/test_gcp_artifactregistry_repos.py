# verifies(L2): gcp/artifactregistry: projects.locations.repositories.create, projects.locations.repositories.get, projects.locations.repositories.list, projects.locations.repositories.patch, projects.locations.repositories.delete
# verifies(L2): gcp/artifactregistry: projects.locations.repositories.getIamPolicy, projects.locations.repositories.setIamPolicy
import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import artifactregistry_v1 as ar
from google.iam.v1 import iam_policy_pb2, policy_pb2
from google.protobuf import field_mask_pb2

from conftest import start

PARENT = "projects/arrepos/locations/us-central1"


@pytest.fixture(scope="module")
def client():
    for url in start():
        yield ar.ArtifactRegistryClient(
            transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=url))


def make(c, rid, **kw):
    return c.create_repository(
        parent=PARENT, repository_id=rid, repository=ar.Repository(format_=ar.Repository.Format.DOCKER, **kw)).result()


def test_repository_lifecycle(client):
    created = make(client, "lifecycle", description="first", labels={"team": "a"})
    name = f"{PARENT}/repositories/lifecycle"
    assert created.name == name and created.format_ == ar.Repository.Format.DOCKER
    assert created.description == "first" and created.labels["team"] == "a" and created.create_time

    got = client.get_repository(name=name)
    assert got.name == name and got.description == "first"

    patched = client.update_repository(
        repository=ar.Repository(name=name, description="second", labels={"team": "b"}),
        update_mask=field_mask_pb2.FieldMask(paths=["description", "labels"]))
    assert patched.description == "second" and patched.labels["team"] == "b"
    assert client.get_repository(name=name).description == "second"

    with pytest.raises(ex.Conflict):
        make(client, "lifecycle")

    client.delete_repository(name=name).result()
    with pytest.raises(ex.NotFound):
        client.get_repository(name=name)
    with pytest.raises(ex.NotFound):
        client.delete_repository(name=name).result()
    with pytest.raises(ex.NotFound):
        client.update_repository(
            repository=ar.Repository(name=name, description="x"),
            update_mask=field_mask_pb2.FieldMask(paths=["description"]))


def test_list_pages(client):
    for i in range(5):
        make(client, f"paged{i}")
    pager = client.list_repositories(request={"parent": PARENT, "page_size": 2})
    pages = list(pager.pages)
    assert len(pages[0].repositories) == 2 and pages[0].next_page_token
    names = [r.name for p in pages for r in p.repositories]
    assert {f"{PARENT}/repositories/paged{i}" for i in range(5)} <= set(names)
    assert len(names) == len(set(names))
    assert list(client.list_repositories(parent="projects/arrepos/locations/europe-west1")) == []


def test_iam_policy(client):
    make(client, "iam")
    res = f"{PARENT}/repositories/iam"
    empty = client.get_iam_policy(request={"resource": res})
    assert not empty.bindings and empty.etag

    binding = policy_pb2.Binding(role="roles/artifactregistry.reader", members=["user:dev@example.com"])
    saved = client.set_iam_policy(request=iam_policy_pb2.SetIamPolicyRequest(
        resource=res, policy=policy_pb2.Policy(bindings=[binding], etag=empty.etag)))
    assert list(saved.bindings) == [binding] and saved.etag != empty.etag
    assert client.get_iam_policy(request={"resource": res}) == saved

    with pytest.raises(ex.Conflict):
        client.set_iam_policy(request=iam_policy_pb2.SetIamPolicyRequest(
            resource=res, policy=policy_pb2.Policy(etag=empty.etag)))

    gone = f"{PARENT}/repositories/nope"
    with pytest.raises(ex.NotFound):
        client.get_iam_policy(request={"resource": gone})
    with pytest.raises(ex.NotFound):
        client.set_iam_policy(request=iam_policy_pb2.SetIamPolicyRequest(resource=gone, policy=policy_pb2.Policy()))
