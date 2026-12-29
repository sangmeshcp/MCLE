# verifies(L2): gcp/cloudresourcemanager: v3.organizations.get, v3.organizations.search, v3.organizations.getIamPolicy, v3.organizations.setIamPolicy, v3.organizations.testIamPermissions
# verifies(L2): gcp/cloudresourcemanager: v3.folders.create, v3.folders.get, v3.folders.list, v3.folders.search, v3.folders.patch, v3.folders.delete, v3.folders.undelete, v3.folders.move, v3.folders.getIamPolicy, v3.folders.setIamPolicy, v3.folders.testIamPermissions
# verifies(L2): gcp/cloudresourcemanager: v3.tagKeys.create, v3.tagKeys.get, v3.tagKeys.list, v3.tagKeys.patch, v3.tagKeys.delete, v3.tagKeys.getIamPolicy, v3.tagKeys.setIamPolicy, v3.tagKeys.testIamPermissions
# verifies(L2): gcp/cloudresourcemanager: v3.tagValues.create, v3.tagValues.get, v3.tagValues.list, v3.tagValues.patch, v3.tagValues.delete, v3.tagValues.getIamPolicy, v3.tagValues.setIamPolicy, v3.tagValues.testIamPermissions
# verifies(L2): gcp/cloudresourcemanager: v3.tagBindings.create, v3.tagBindings.list, v3.tagBindings.delete, v3.operations.get
import uuid

import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import resourcemanager_v3 as rm

ORG = "organizations/123456789012"


def client(cls, url):
    return cls(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=url))


def policy(c, name, permission):
    binding = {"role": "roles/owner", "members": ["allUsers"]}
    c.set_iam_policy(request={"resource": name, "policy": {"bindings": [binding]}})
    assert c.get_iam_policy(request={"resource": name}).bindings[0].role == "roles/owner"
    assert c.test_iam_permissions(request={"resource": name, "permissions": [permission]}).permissions


def test_organizations_and_folders(mcle):
    orgs = client(rm.OrganizationsClient, mcle)
    found = next(iter(orgs.search_organizations(request={"query": "domain:example.com"})))
    assert found.name == ORG and found.display_name == "example.com"
    assert orgs.get_organization(name=ORG).name == ORG
    policy(orgs, ORG, "resourcemanager.organizations.get")

    folders = client(rm.FoldersClient, mcle)
    label = "f-" + uuid.uuid4().hex[:8]
    top = folders.create_folder(folder={"parent": ORG, "display_name": label}).result()
    sub = folders.create_folder(folder={"parent": top.name, "display_name": "sub"}).result()
    with pytest.raises(ex.BadRequest):
        folders.create_folder(folder={"parent": ORG, "display_name": label}).result()
    assert folders.get_folder(name=sub.name).parent == top.name
    assert [f.name for f in folders.list_folders(parent=top.name)] == [sub.name]
    assert [f.name for f in folders.search_folders(query=f"displayName={label}")] == [top.name]
    renamed = folders.update_folder(folder={"name": sub.name, "display_name": "other"}, update_mask={"paths": ["display_name"]}).result()
    assert renamed.display_name == "other"
    with pytest.raises(ex.BadRequest):
        folders.delete_folder(name=top.name).result()
    policy(folders, top.name, "resourcemanager.folders.get")
    assert folders.move_folder(name=sub.name, destination_parent=ORG).result().parent == ORG
    assert folders.delete_folder(name=top.name).result().state.name == "DELETE_REQUESTED"
    assert folders.undelete_folder(name=top.name).result().state.name == "ACTIVE"


def test_tags(mcle):
    keys, values, bindings = (client(c, mcle) for c in (rm.TagKeysClient, rm.TagValuesClient, rm.TagBindingsClient))
    project = "projects/tags-" + uuid.uuid4().hex[:8]
    key = keys.create_tag_key(tag_key={"parent": project, "short_name": "env"}).result()
    with pytest.raises(ex.Conflict):
        keys.create_tag_key(tag_key={"parent": project, "short_name": "env"}).result()
    value = values.create_tag_value(tag_value={"parent": key.name, "short_name": "prod"}).result()
    assert value.namespaced_name == key.namespaced_name + "/prod"
    assert keys.get_tag_key(name=key.name).short_name == "env"
    assert values.get_tag_value(name=value.name).parent == key.name
    assert [k.name for k in keys.list_tag_keys(parent=project)] == [key.name]
    assert [v.name for v in values.list_tag_values(parent=key.name)] == [value.name]
    for c, item in ((keys, key), (values, value)):
        policy(c, item.name, "resourcemanager.tagKeys.get")
    mask = {"paths": ["description"]}
    assert keys.update_tag_key(tag_key={"name": key.name, "description": "k"}, update_mask=mask).result().description == "k"
    assert values.update_tag_value(tag_value={"name": value.name, "description": "v"}, update_mask=mask).result().description == "v"

    target = f"//cloudresourcemanager.googleapis.com/{project}"
    bound = bindings.create_tag_binding(tag_binding={"parent": target, "tag_value": value.name}).result()
    assert [b.name for b in bindings.list_tag_bindings(parent=target)] == [bound.name]
    with pytest.raises(ex.BadRequest):
        values.delete_tag_value(name=value.name).result()
    bindings.delete_tag_binding(name=bound.name).result()
    values.delete_tag_value(name=value.name).result()
    keys.delete_tag_key(name=key.name).result()
    with pytest.raises(ex.NotFound):
        keys.get_tag_key(name=key.name)
