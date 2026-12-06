# verifies(L2): gcp/parametermanager: projects.locations.parameters.create, projects.locations.parameters.get, projects.locations.parameters.list, projects.locations.parameters.patch, projects.locations.parameters.delete
# verifies(L2): gcp/parametermanager: projects.locations.parameters.versions.create, projects.locations.parameters.versions.get, projects.locations.parameters.versions.list
# verifies(L2): gcp/parametermanager: projects.locations.parameters.versions.patch, projects.locations.parameters.versions.delete, projects.locations.parameters.versions.render
import json
import uuid

import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import parametermanager_v1 as pm
from google.cloud import secretmanager
from google.protobuf import field_mask_pb2


@pytest.fixture
def clients(mcle):
    kw = dict(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))
    return pm.ParameterManagerClient(**kw), secretmanager.SecretManagerServiceClient(**kw)


@pytest.fixture
def parent():
    return f"projects/p{uuid.uuid4().hex[:6]}/locations/global"


def test_parameters_and_versions(clients, parent):
    c, _ = clients
    p = c.create_parameter(parent=parent, parameter_id="app", parameter={"format_": "JSON", "labels": {"env": "dev"}})
    assert p.name == f"{parent}/parameters/app" and p.format_ == pm.ParameterFormat.JSON
    assert p.policy_member.iam_policy_name_principal.endswith(p.name)
    with pytest.raises(ex.Conflict):
        c.create_parameter(parent=parent, parameter_id="app", parameter={})
    c.create_parameter(parent=parent, parameter_id="other", parameter={"labels": {"env": "prod"}})
    assert [x.name.rsplit("/", 1)[1] for x in c.list_parameters(parent=parent)] == ["app", "other"]
    assert [x.name.rsplit("/", 1)[1] for x in c.list_parameters(request={"parent": parent, "filter": "labels.env=prod"})] == ["other"]
    up = c.update_parameter(parameter={"name": p.name, "labels": {"env": "qa"}},
                            update_mask=field_mask_pb2.FieldMask(paths=["labels"]))
    assert up.labels == {"env": "qa"} and c.get_parameter(name=p.name).labels == {"env": "qa"}

    with pytest.raises(ex.BadRequest):
        c.create_parameter_version(parent=p.name, parameter_version_id="bad",
                                   parameter_version={"payload": {"data": b"{not json"}})
    v1 = c.create_parameter_version(parent=p.name, parameter_version_id="v1",
                                    parameter_version={"payload": {"data": b'{"a": 1}'}})
    assert v1.name == f"{p.name}/versions/v1" and v1.payload.data == b'{"a": 1}'
    c.create_parameter_version(parent=p.name, parameter_version_id="v2",
                               parameter_version={"payload": {"data": b'{"a": 2}'}})
    with pytest.raises(ex.Conflict):
        c.create_parameter_version(parent=p.name, parameter_version_id="v2",
                                   parameter_version={"payload": {"data": b"{}"}})
    basic = c.get_parameter_version(request={"name": v1.name, "view": pm.View.BASIC})
    assert basic.payload.data == b""
    assert c.get_parameter_version(name=v1.name).payload.data == b'{"a": 1}'
    assert [v.name.rsplit("/", 1)[1] for v in c.list_parameter_versions(parent=p.name)] == ["v1", "v2"]

    off = c.update_parameter_version(parameter_version={"name": v1.name, "disabled": True},
                                     update_mask=field_mask_pb2.FieldMask(paths=["disabled"]))
    assert off.disabled is True
    with pytest.raises(ex.BadRequest):
        c.render_parameter_version(name=v1.name)

    with pytest.raises(ex.BadRequest):
        c.delete_parameter(name=p.name)
    c.delete_parameter_version(name=v1.name)
    c.delete_parameter_version(name=f"{p.name}/versions/v2")
    with pytest.raises(ex.NotFound):
        c.get_parameter_version(name=v1.name)
    c.delete_parameter(name=p.name)
    with pytest.raises(ex.NotFound):
        c.get_parameter(name=p.name)


def test_render_resolves_secret_references(clients, parent):
    c, sm = clients
    project = parent.split("/")[1]
    secret = sm.create_secret(parent=f"projects/{project}", secret_id="db",
                              secret={"replication": {"automatic": {}}})
    sm.add_secret_version(parent=secret.name, payload={"data": b"hunter2"})
    p = c.create_parameter(parent=parent, parameter_id="cfg", parameter={"format_": "JSON"})
    doc = {"user": "app", "password": f"__REF__(//secretmanager.googleapis.com/{secret.name}/versions/1)",
           "latest": f'__REF__("//secretmanager.googleapis.com/{secret.name}/versions/latest")'}
    v = c.create_parameter_version(parent=p.name, parameter_version_id="v1",
                                   parameter_version={"payload": {"data": json.dumps(doc).encode()}})
    r = c.render_parameter_version(name=v.name)
    assert r.parameter_version == v.name
    assert json.loads(r.rendered_payload) == {"user": "app", "password": "hunter2", "latest": "hunter2"}
    assert b"__REF__" in r.payload.data

    missing = c.create_parameter_version(parent=p.name, parameter_version_id="v2", parameter_version={"payload": {
        "data": json.dumps({"x": f'__REF__("//secretmanager.googleapis.com/{secret.name}/versions/9")'}).encode()}})
    with pytest.raises(ex.NotFound):
        c.render_parameter_version(name=missing.name)
