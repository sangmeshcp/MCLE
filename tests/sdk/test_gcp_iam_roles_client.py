# verifies(L2): gcp/iam: projects.roles.create, projects.roles.get, projects.roles.list, projects.roles.patch
# verifies(L2): gcp/iam: organizations.roles.create, organizations.roles.get, organizations.roles.list, organizations.roles.patch
"""Custom roles through the discovery client."""
import uuid

import google_auth_httplib2
import httplib2
import pytest
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from googleapiclient.discovery import build
from googleapiclient.errors import HttpError


@pytest.mark.parametrize("parent", ["projects/roleclient", "organizations/42"])
def test_custom_roles(mcle, parent):
    iam = build("iam", "v1", http=google_auth_httplib2.AuthorizedHttp(AnonymousCredentials(), httplib2.Http(proxy_info=None)),
                client_options=ClientOptions(api_endpoint=mcle))
    roles = iam.projects().roles() if parent.startswith("projects/") else iam.organizations().roles()
    ids = [f"r{uuid.uuid4().hex[:8]}" for _ in range(3)]
    for role_id in ids:
        made = roles.create(parent=parent, body={"roleId": role_id, "role": {
            "title": "Reader", "includedPermissions": ["storage.objects.get"]}}).execute()
        assert made["name"] == f"{parent}/roles/{role_id}" and made["etag"]
    name = f"{parent}/roles/{ids[0]}"
    for bad, code in ((ids[0], 409), ("no spaces", 400)):
        with pytest.raises(HttpError) as err:
            roles.create(parent=parent, body={"roleId": bad, "role": {}}).execute()
        assert err.value.resp.status == code
    got = roles.get(name=name).execute()
    assert got["includedPermissions"] == ["storage.objects.get"]
    patched = roles.patch(name=name, updateMask="title", body={"title": "Writer", "etag": got["etag"]}).execute()
    assert patched["title"] == "Writer" and patched["includedPermissions"] == ["storage.objects.get"]
    with pytest.raises(HttpError) as err:
        roles.patch(name=name, updateMask="title", body={"title": "Late", "etag": got["etag"]}).execute()
    assert err.value.resp.status == 409
    first = roles.list(parent=parent, pageSize=2).execute()
    rest = roles.list(parent=parent, pageSize=2, pageToken=first["nextPageToken"]).execute()
    assert sorted(r["name"].rsplit("/", 1)[1] for r in first["roles"] + rest["roles"]) == sorted(ids)
    with pytest.raises(HttpError) as err:
        roles.get(name=f"{parent}/roles/absent").execute()
    assert err.value.resp.status == 404
