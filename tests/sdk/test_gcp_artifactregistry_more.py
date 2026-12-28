# verifies(L2): gcp/artifactregistry: projects.locations.repositories.rules.create, projects.locations.repositories.rules.get, projects.locations.repositories.rules.list, projects.locations.repositories.rules.patch, projects.locations.repositories.rules.delete
import uuid

import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import artifactregistry_v1 as ar


def test_rules_and_cleanup_policies(mcle):
    c = ar.ArtifactRegistryClient(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))
    parent = f"projects/ar-{uuid.uuid4().hex[:8]}/locations/us"
    policies = {"old": {"id": "old", "action": "DELETE", "condition": {"tag_state": "UNTAGGED"}},
                "new": {"id": "new", "action": "KEEP", "most_recent_versions": {"keep_count": 3}}}
    repo = c.create_repository(parent=parent, repository_id="r", repository={"format_": "DOCKER", "cleanup_policies": policies}).result()
    assert set(c.get_repository(name=repo.name).cleanup_policies) == {"old", "new"}
    with pytest.raises(ex.BadRequest):
        c.update_repository(repository={"name": repo.name, "cleanup_policies": {"x": {"id": "x", "action": "DELETE"}}}, update_mask={"paths": ["cleanup_policies"]})

    rule = c.create_rule(parent=repo.name, rule_id="deny", rule={"action": "DENY", "operation": "DOWNLOAD"})
    assert c.get_rule(name=rule.name).action.name == "DENY"
    assert [r.name for r in c.list_rules(parent=repo.name)] == [rule.name]
    updated = c.update_rule(rule={"name": rule.name, "action": "ALLOW"}, update_mask={"paths": ["action"]})
    assert updated.action.name == "ALLOW"
    c.delete_rule(name=rule.name)
    with pytest.raises(ex.NotFound):
        c.get_rule(name=rule.name)
