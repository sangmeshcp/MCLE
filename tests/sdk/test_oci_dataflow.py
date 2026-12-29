# verifies(L1): oci/dataflow: CreateApplication, GetApplication, ListApplications, UpdateApplication, DeleteApplication, ChangeApplicationCompartment
# verifies(L1): oci/dataflow: CreateRun, GetRun, ListRuns, UpdateRun, DeleteRun, ChangeRunCompartment
"""OCI Data Flow records with the OCI SDK. Runs are accepted and never start."""
import oci
import pytest
from conftest import start
from test_oci_iam import TENANCY
from test_oci_iam_compartments import Tenant, enforce

M = oci.data_flow.models
NO_RETRY = oci.retry.NoneRetryStrategy()
COMP = "ocid1.compartment.oc1..flow"
MOVED = "ocid1.compartment.oc1..moved"


def client(config, signer, url):
    return oci.data_flow.DataFlowClient(config, signer=signer, service_endpoint=url, retry_strategy=NO_RETRY)


def application(compartment, name="etl"):
    return M.CreateApplicationDetails(
        compartment_id=compartment, display_name=name, driver_shape="VM.Standard.E4.Flex",
        executor_shape="VM.Standard.E4.Flex", language="PYTHON", num_executors=2, spark_version="3.5.0",
        file_uri="oci://jobs@n/etl.py")


def refused(status, call):
    with pytest.raises(oci.exceptions.ServiceError) as e:
        call()
    assert e.value.status == status, e.value
    return e.value


def test_applications_and_runs(mcle, tmp_path):
    t = Tenant(mcle, tmp_path)
    flow = client(t.cfg, t.admin, mcle)
    app = flow.create_application(application(COMP)).data
    assert app.lifecycle_state == "ACTIVE" and app.id.startswith("ocid1.dataflowapplication.")
    assert [a.id for a in flow.list_applications(COMP).data] == [app.id]
    flow.update_application(application_id=app.id, update_application_details=M.UpdateApplicationDetails(num_executors=4))
    assert flow.get_application(app.id).data.num_executors == 4

    run = flow.create_run(M.CreateRunDetails(compartment_id=COMP, application_id=app.id)).data
    assert (run.lifecycle_state, run.display_name, run.num_executors, run.file_uri) == (
        "ACCEPTED", "etl", 4, "oci://jobs@n/etl.py")
    assert "does not run" in flow.get_run(run.id).data.lifecycle_details
    assert [r.id for r in flow.list_runs(COMP, application_id=app.id).data] == [run.id]
    flow.update_run(run_id=run.id, update_run_details=M.UpdateRunDetails(freeform_tags={"a": "b"}))
    assert flow.get_run(run.id).data.freeform_tags == {"a": "b"}
    flow.change_run_compartment(run_id=run.id, change_run_compartment_details=M.ChangeRunCompartmentDetails(compartment_id=MOVED))
    assert [r.id for r in flow.list_runs(MOVED).data] == [run.id]
    flow.delete_run(run.id)
    assert flow.get_run(run.id).data.lifecycle_state == "CANCELED"
    refused(409, lambda: flow.delete_run(run.id))

    flow.change_application_compartment(application_id=app.id, change_application_compartment_details=M.ChangeApplicationCompartmentDetails(compartment_id=MOVED))
    assert [a.id for a in flow.list_applications(MOVED).data] == [app.id]
    flow.delete_application(app.id)
    assert flow.get_application(app.id).data.lifecycle_state == "DELETED"
    refused(404, lambda: flow.create_run(M.CreateRunDetails(compartment_id=COMP, application_id=app.id)))
    refused(404, lambda: flow.delete_application(app.id))


def test_dataflow_permissions_under_enforce(tmp_path):
    for url in start():
        tenant = Tenant(url, tmp_path)
        allowed = tenant.compartment(TENANCY, "flow")
        sibling = tenant.compartment(TENANCY, "other")

        def principal(name, *statements):
            config, signer = tenant.principal(name, *statements)
            return client(config, signer, url)

        grant = "Allow group {group} to %s in compartment id " + allowed
        owners = principal("owners", grant % "manage dataflow-family")
        readers = principal("readers", grant % "read dataflow-application")
        enforce(url)
        app = owners.create_application(application(allowed)).data
        assert readers.get_application(app.id).data.id == app.id
        owners.create_run(M.CreateRunDetails(compartment_id=allowed, application_id=app.id))
        for call in (lambda: owners.create_application(application(sibling)),
                     lambda: readers.delete_application(app.id),
                     lambda: readers.create_run(M.CreateRunDetails(compartment_id=allowed, application_id=app.id)),
                     lambda: readers.list_runs(allowed)):
            assert refused(404, call).code == "NotAuthorizedOrNotFound"
