# verifies(L2): gcp/clouddeploy: projects.locations.deliveryPipelines.create, projects.locations.deliveryPipelines.get, projects.locations.deliveryPipelines.list, projects.locations.deliveryPipelines.patch, projects.locations.deliveryPipelines.delete
# verifies(L2): gcp/clouddeploy: projects.locations.targets.create, projects.locations.targets.get, projects.locations.targets.list, projects.locations.targets.patch, projects.locations.targets.delete
# verifies(L2): gcp/clouddeploy: projects.locations.customTargetTypes.create, projects.locations.customTargetTypes.get, projects.locations.customTargetTypes.list, projects.locations.customTargetTypes.patch, projects.locations.customTargetTypes.delete
# verifies(L2): gcp/clouddeploy: projects.locations.deliveryPipelines.getIamPolicy, projects.locations.deliveryPipelines.setIamPolicy, projects.locations.deliveryPipelines.testIamPermissions
# verifies(L2): gcp/clouddeploy: projects.locations.targets.getIamPolicy, projects.locations.targets.setIamPolicy, projects.locations.targets.testIamPermissions
# verifies(L2): gcp/clouddeploy: projects.locations.customTargetTypes.getIamPolicy, projects.locations.customTargetTypes.setIamPolicy
# verifies(L2): gcp/clouddeploy: projects.locations.operations.get, projects.locations.operations.list, projects.locations.operations.cancel, projects.locations.operations.delete
"""Cloud Deploy through Google's discovery client."""
import json
import pathlib
import uuid

import httplib2
import pytest
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

SPEC = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api" / "clouddeploy.v1.json"


def status(call):
    with pytest.raises(HttpError) as e:
        call.execute()
    return e.value.resp.status


def test_pipelines_and_targets(mcle):
    options = {"api_endpoint": f"{mcle}/_gcp/clouddeploy/"}
    api = build_from_document(SPEC.read_text(), http=httplib2.Http(), client_options=options).projects().locations()
    parent = f"projects/cd{uuid.uuid4().hex[:8]}/locations/us-central1"
    pipelines, targets, types = api.deliveryPipelines(), api.targets(), api.customTargetTypes()

    body = {"serialPipeline": {"stages": [{"targetId": "staging"}, {"targetId": "prod"}]}}
    op = pipelines.create(parent=parent, deliveryPipelineId="web", body=body).execute()
    assert op["done"]
    name = f"{parent}/deliveryPipelines/web"
    held = pipelines.get(name=name).execute()
    condition = held["condition"]["targetsPresentCondition"]
    assert condition["status"] is False and len(condition["missingTargets"]) == 2

    for target in ("staging", "prod"):
        targets.create(parent=parent, targetId=target, body={"run": {"location": parent}}).execute()
    assert pipelines.get(name=name).execute()["condition"]["targetsPresentCondition"]["status"] is True
    assert [t["targetId"] for t in targets.list(parent=parent).execute()["targets"]] == ["prod", "staging"]
    assert status(targets.create(parent=parent, targetId="none", body={})) == 400
    assert status(targets.create(parent=parent, targetId="two", body={"run": {"location": "x"}, "gke": {}})) == 400
    assert status(targets.create(parent=parent, targetId="prod", body={"run": {"location": "x"}})) == 409
    assert status(targets.create(parent=parent, targetId="dry", body={"run": {"location": "x"}},
                                 validateOnly=True)) == 400
    targets.patch(name=f"{parent}/targets/prod", updateMask="requireApproval", body={"requireApproval": True}).execute()
    assert targets.get(name=f"{parent}/targets/prod").execute()["requireApproval"] is True

    pipelines.patch(name=name, updateMask="suspended", body={"suspended": True}).execute()
    assert pipelines.list(parent=parent).execute()["deliveryPipelines"][0]["suspended"] is True
    assert status(pipelines.patch(name=name, updateMask="description", body={"description": "d", "etag": "stale"})) == 409

    types.create(parent=parent, customTargetTypeId="vm", body={"customActions": {"deployAction": "deploy"}}).execute()
    custom = f"{parent}/customTargetTypes/vm"
    types.patch(name=custom, updateMask="description", body={"description": "machines"}).execute()
    assert types.get(name=custom).execute()["description"] == "machines"
    assert len(types.list(parent=parent).execute()["customTargetTypes"]) == 1

    policy = {"bindings": [{"role": "roles/clouddeploy.viewer", "members": ["user:a@example.com"]}]}
    for collection, resource in ((pipelines, name), (targets, f"{parent}/targets/prod"), (types, custom)):
        collection.setIamPolicy(resource=resource, body={"policy": policy}).execute()
        assert collection.getIamPolicy(resource=resource).execute()["bindings"] == policy["bindings"]
    for collection, resource in ((pipelines, name), (targets, f"{parent}/targets/prod")):
        asked = {"permissions": ["clouddeploy.targets.get"]}
        granted = collection.testIamPermissions(resource=resource, body=asked).execute()
        assert set(granted.get("permissions", [])) <= set(asked["permissions"])

    operations = api.operations()
    assert operations.get(name=op["name"]).execute()["done"] is True
    assert op["name"] in [o["name"] for o in operations.list(name=parent).execute()["operations"]]
    operations.cancel(name=op["name"], body={}).execute()
    operations.delete(name=op["name"]).execute()
    assert status(operations.get(name=op["name"])) == 404

    pipelines.delete(name=name).execute()
    targets.delete(name=f"{parent}/targets/prod").execute()
    types.delete(name=custom).execute()
    assert status(pipelines.get(name=name)) == 404
