# verifies(L2): gcp/iam: projects.locations.workloadIdentityPools.listAttestationRules
"""A pool has no attestation rules, as MCLE issues no workload certificates."""
import pathlib
import uuid

import httplib2
from googleapiclient.discovery import build_from_document

SPECS = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api"


def test_attestation_rules_are_empty(mcle):
    doc = (SPECS / "iam.v1.json").read_text()
    iam = build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": mcle + "/"})
    pools = iam.projects().locations().workloadIdentityPools()
    parent = f"projects/p{uuid.uuid4().hex[:8]}/locations/global"
    pools.create(parent=parent, workloadIdentityPoolId="ci-pool", body={}).execute()
    listed = pools.listAttestationRules(resource=f"{parent}/workloadIdentityPools/ci-pool").execute()
    assert listed.get("attestationRules", []) == []
