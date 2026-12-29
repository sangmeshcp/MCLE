# verifies(L2): azure/redis: AccessPolicy_CreateUpdate, AccessPolicy_Get, AccessPolicy_Delete, AccessPolicy_List, AccessPolicyAssignment_CreateUpdate, AccessPolicyAssignment_Get, AccessPolicyAssignment_Delete, AccessPolicyAssignment_List
import uuid

import pytest
from azure.core.exceptions import ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.redis import RedisManagementClient

SUB = "00000000-0000-0000-0000-000000000000"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _Unused:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


def test_access_policies_and_assignments(mcle):
    client = RedisManagementClient(_Unused(), SUB, base_url=mcle, authentication_policy=_Bearer())
    rg, name = f"rg{uuid.uuid4().hex[:8]}", f"cache{uuid.uuid4().hex[:10]}"
    client.redis.begin_create(
        rg, name, {"location": "eastus", "sku": {"name": "Basic", "family": "C", "capacity": 0}}).result()
    cases = [
        (client.access_policy, "reader", {"properties": {"permissions": "+get +hget"}}),
        (client.access_policy_assignment, "me", {"properties": {
            "accessPolicyName": "reader", "objectId": str(uuid.uuid4()), "objectIdAlias": "me"}}),
    ]
    for ops, child, body in cases:
        ops.begin_create_update(rg, name, child, body).result()
        assert ops.get(rg, name, child).name == child
        assert [x.name for x in ops.list(rg, name)] == [child]
    for ops, child, _ in reversed(cases):
        ops.begin_delete(rg, name, child).result()
        with pytest.raises(ResourceNotFoundError):
            ops.get(rg, name, child)
