"""Azure management clients for a principal that holds one role, with access checks enforced."""
import pytest

from test_azure_rbac import SUB
from test_azure_rbac_resources import Enforced, https, principal  # noqa: F401

ARM = "https://management.azure.com/.default"


def holder(https, monkeypatch, role, client, scope=f"/subscriptions/{SUB}"):
    """A client of type `client` for a new principal holding `role` at `scope`."""
    cred, _ = principal(https, monkeypatch, scope, role)
    return client(cred, SUB, base_url=https[1], credential_scopes=[ARM])
