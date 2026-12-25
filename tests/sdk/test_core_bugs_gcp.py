"""Regressions for small bugs in Google routing."""
import urllib.error
import urllib.request

import pytest


@pytest.mark.parametrize("path", [
    "/v1/organizations/123", "/v1/folders/456", "/v1/organizations:search", "/v3/organizations/123",
])
def test_organization_and_folder_paths_are_google(mcle, path):
    try:
        response = urllib.request.urlopen(mcle + path)
    except urllib.error.HTTPError as e:
        response = e
    assert response.headers["Content-Type"].startswith("application/json")
