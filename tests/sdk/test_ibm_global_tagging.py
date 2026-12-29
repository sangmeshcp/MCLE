# verifies(L2): ibm/globaltagging: attach_tag, detach_tag, list_tags, delete_tag, delete_tag_all, search
import pytest
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import GlobalSearchV2, GlobalTaggingV1

CRN_A = "crn:v1:bluemix:public:cloud-object-storage:global:a/acct:11111111-1111-1111-1111-111111111111::"
CRN_C = "crn:v1:bluemix:public:cloud-object-storage:global:a/acct:33333333-3333-3333-3333-333333333333::"
CRN_D = "crn:v1:bluemix:public:cloud-object-storage:global:a/acct:44444444-4444-4444-4444-444444444444::"
CRN_B = "crn:v1:bluemix:public:cloud-object-storage:global:a/acct:22222222-2222-2222-2222-222222222222::"


@pytest.fixture
def clients(mcle):
    auth = IAMAuthenticator("any-api-key", url=mcle)
    tags = GlobalTaggingV1(authenticator=auth)
    tags.set_service_url(mcle)
    tags.set_default_headers({"Host": "tags.global-search-tagging.cloud.ibm.com"})
    search = GlobalSearchV2(authenticator=auth)
    search.set_service_url(mcle)
    search.set_default_headers({"Host": "api.global-search-tagging.cloud.ibm.com"})
    return tags, search


def names(resp):
    return [t["name"] for t in resp.get_result()["items"]]


def res(*crns):
    return [{"resource_id": c} for c in crns]


def test_tags_attach_list_detach(clients):
    tags, search = clients
    r = tags.attach_tag(resources=res(CRN_A, CRN_B), tag_names=["Env:Prod", "team:core"], tag_type="user").get_result()
    assert [x["resource_id"] for x in r["results"]] == [CRN_A, CRN_B] and not any(x["is_error"] for x in r["results"])

    assert names(tags.list_tags(attached_to=CRN_A)) == ["env:prod", "team:core"]
    assert names(tags.list_tags()) == ["env:prod", "team:core"]
    assert tags.list_tags(attached_to=CRN_A).get_result()["total_count"] == 2
    assert names(tags.list_tags(attached_to=CRN_A, tag_type="access")) == []

    tags.attach_tag(resources=res(CRN_A), tag_names=["only:a", "env:prod"])
    assert names(tags.list_tags(attached_to=CRN_A)) == ["env:prod", "only:a", "team:core"]
    tags.attach_tag(resources=res(CRN_A), tag_names=["acc:x"], tag_type="access")
    assert names(tags.list_tags(attached_to=CRN_A, tag_type="access")) == ["acc:x"]
    assert "acc:x" not in names(tags.list_tags(attached_to=CRN_A))

    found = search.search(query=f'crn:"{CRN_A}"').get_result()["items"]
    assert [i["crn"] for i in found] == [CRN_A] and sorted(found[0]["tags"]) == ["env:prod", "only:a", "team:core"]
    assert sorted(search.search(query=f'crn:"{CRN_B}"').get_result()["items"][0]["tags"]) == ["env:prod", "team:core"]

    tags.detach_tag(resources=res(CRN_A), tag_names=["only:a"])
    assert names(tags.list_tags(attached_to=CRN_A)) == ["env:prod", "team:core"]
    assert names(tags.list_tags()) == ["env:prod", "team:core"]


def test_tags_delete_only_unused(clients):
    tags, _ = clients
    tags.attach_tag(resources=res(CRN_C, CRN_D), tag_names=["x:1", "y:2"])

    r = tags.delete_tag("x:1").get_result()
    assert r["results"] == [{"tag_name": "x:1", "is_error": True}]
    assert names(tags.list_tags(attached_to=CRN_C)) == ["x:1", "y:2"]
    assert names(tags.list_tags(attached_to=CRN_D)) == ["x:1", "y:2"]

    all_ = tags.delete_tag_all(tag_type="user").get_result()
    assert all_["errors"] is False and all_["items"] == [] and all_["total_count"] == 0
    assert names(tags.list_tags(attached_to=CRN_C)) == ["x:1", "y:2"]

    tags.detach_tag(resources=res(CRN_C, CRN_D), tag_names=["x:1"])
    assert tags.delete_tag("x:1").get_result()["results"] == [{"tag_name": "x:1", "is_error": False}]
    assert names(tags.list_tags(attached_to=CRN_C)) == ["y:2"]


# verifies(L2): ibm/globaltagging: create_tag
def test_create_tag(mcle):
    c = GlobalTaggingV1(authenticator=IAMAuthenticator("any-api-key", url=mcle))
    c.set_service_url(mcle)
    c.set_default_headers({"Host": "tags.global-search-tagging.cloud.ibm.com"})
    made = c.create_tag(["env:Prod"], tag_type="access").get_result()["results"]
    assert made == [{"tag_name": "env:prod", "is_error": False}]
    assert "env:prod" in [t["name"] for t in c.list_tags(tag_type="access").get_result()["items"]]
    c.delete_tag("env:prod", tag_type="access")
    assert "env:prod" not in [t["name"] for t in c.list_tags(tag_type="access").get_result()["items"]]
