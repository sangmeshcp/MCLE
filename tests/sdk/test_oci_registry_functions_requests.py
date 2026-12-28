# verifies(L2): oci/artifacts: UpdateContainerRepository
# verifies(L2): oci/functions: GetWorkRequest, ListWorkRequests, ListWorkRequestErrors, ListWorkRequestLogs
import oci
import pytest

from test_oci_iam_compartments import Tenant

COMP = "ocid1.compartment.oc1..c"


def test_repository_update(mcle, tmp_path):
    t = Tenant(mcle, tmp_path)
    c = oci.artifacts.ArtifactsClient(t.cfg, signer=t.admin, service_endpoint=mcle)
    M = oci.artifacts.models
    repo = c.create_container_repository(M.CreateContainerRepositoryDetails(
        compartment_id=COMP, display_name="upd/app")).data
    c.update_container_repository(repo.id, M.UpdateContainerRepositoryDetails(
        is_immutable=True, freeform_tags={"team": "a"}))
    got = c.get_container_repository(repo.id).data
    assert got.is_immutable and got.freeform_tags == {"team": "a"} and got.display_name == "upd/app"


# The floor SDK has no client for the Functions work request paths.
@pytest.mark.skipif(not hasattr(oci.functions, "WorkRequestManagementClient"), reason="needs a newer oci")
def test_functions_work_requests(mcle, tmp_path):
    t = Tenant(mcle, tmp_path)
    mgmt = oci.functions.FunctionsManagementClient(t.cfg, signer=t.admin, service_endpoint=mcle)
    wrs = oci.functions.WorkRequestManagementClient(t.cfg, signer=t.admin, service_endpoint=mcle)
    made = mgmt.create_application(oci.functions.models.CreateApplicationDetails(
        compartment_id=COMP, display_name="wr-app", subnet_ids=[]))
    wr = made.headers["opc-work-request-id"]
    got = wrs.get_work_request(wr).data
    assert (got.operation_type, got.status) == ("CREATE_APPLICATION", "SUCCEEDED")
    assert wr in [w.id for w in wrs.list_work_requests(COMP).data.items]
    assert wrs.list_work_request_errors(wr).data.items == []
    assert wrs.list_work_request_logs(wr).data.items == []
