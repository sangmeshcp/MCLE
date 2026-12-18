# verifies(L2): gcp/serviceusage: services.enable, services.disable, services.get, services.list, services.batchEnable, services.batchGet
import uuid

import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import service_usage_v1 as su


@pytest.fixture
def c(mcle):
    return su.ServiceUsageClient(
        transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))


@pytest.fixture
def parent():
    return "projects/su" + uuid.uuid4().hex[:8]


def test_enable_disable_get(c, parent):
    name = f"{parent}/services/pubsub.googleapis.com"
    assert c.get_service(request={"name": name}).state == su.State.DISABLED

    op = c.enable_service(request={"name": name})
    resp = op.result()
    assert resp.service.state == su.State.ENABLED and resp.service.name == name
    got = c.get_service(request={"name": name})
    assert got.state == su.State.ENABLED and got.parent == parent
    assert got.config.name == "pubsub.googleapis.com"

    c.enable_service(request={"name": name}).result()
    assert c.get_service(request={"name": name}).state == su.State.ENABLED

    resp = c.disable_service(request={"name": name}).result()
    assert resp.service.state == su.State.DISABLED
    assert c.get_service(request={"name": name}).state == su.State.DISABLED


def test_batch_enable_and_batch_get(c, parent):
    ids = ["run.googleapis.com", "compute.googleapis.com", "sqladmin.googleapis.com"]
    resp = c.batch_enable_services(request={"parent": parent, "service_ids": ids}).result()
    assert sorted(s.config.name for s in resp.services) == sorted(ids)
    assert all(s.state == su.State.ENABLED for s in resp.services)

    names = [f"{parent}/services/{i}" for i in ids[:2]] + [f"{parent}/services/never.googleapis.com"]
    got = c.batch_get_services(request={"parent": parent, "names": names})
    assert [s.name for s in got.services] == names
    assert [s.state for s in got.services] == [su.State.ENABLED, su.State.ENABLED, su.State.DISABLED]


def test_list_and_filter(c, parent):
    assert list(c.list_services(request={"parent": parent})) == []
    c.batch_enable_services(request={"parent": parent, "service_ids": ["a.googleapis.com", "b.googleapis.com"]}).result()
    c.disable_service(request={"name": f"{parent}/services/b.googleapis.com"}).result()

    everything = list(c.list_services(request={"parent": parent}))
    assert sorted(s.config.name for s in everything) == ["a.googleapis.com", "b.googleapis.com"]
    enabled = list(c.list_services(request={"parent": parent, "filter": "state:ENABLED"}))
    assert [s.config.name for s in enabled] == ["a.googleapis.com"]
    other = list(c.list_services(request={"parent": "projects/su-other"}))
    assert other == []


def test_projects_are_isolated(c, parent):
    other = "projects/su" + uuid.uuid4().hex[:8]
    c.enable_service(request={"name": f"{parent}/services/x.googleapis.com"}).result()
    assert c.get_service(request={"name": f"{other}/services/x.googleapis.com"}).state == su.State.DISABLED


def test_errors(c, parent):
    with pytest.raises(ex.BadRequest):
        c.batch_enable_services(request={"parent": parent, "service_ids": []}).result()
    with pytest.raises(ex.BadRequest):
        c.batch_enable_services(
            request={"parent": parent, "service_ids": [f"s{i}.googleapis.com" for i in range(21)]}).result()
    with pytest.raises(ex.BadRequest):
        c.batch_get_services(request={"parent": parent, "names": [f"{parent}/services/s{i}.googleapis.com" for i in range(21)]})
    with pytest.raises(ex.BadRequest):
        c.batch_get_services(request={"parent": parent, "names": ["projects/other/services/a.googleapis.com"]})
    with pytest.raises(ex.BadRequest):
        c.get_service(request={"name": f"{parent}/services/not-a-service"})
    with pytest.raises(ex.BadRequest):
        c.enable_service(request={"name": f"{parent}/services/not-a-service"}).result()
