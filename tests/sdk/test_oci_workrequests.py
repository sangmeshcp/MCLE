"""The Work Requests API through the OCI SDK, over work requests other services record."""
import uuid

import oci
import pytest

from conftest import start
from test_oci_iam_compartments import TENANCY, Tenant, enforce

# verifies(L2): oci/workrequests: GetWorkRequest, ListWorkRequestErrors, ListWorkRequestLogs

NO_RETRY = oci.retry.NoneRetryStrategy()


def test_work_requests_and_permissions(tmp_path):
    for url in start():
        tenant = Tenant(url, tmp_path)
        compartment = tenant.compartment(TENANCY, "mail")
        sibling = tenant.compartment(TENANCY, "other")

        def client(kind, name, *statements):
            config, signer = tenant.principal(name, *statements)
            return kind(config, signer=signer, service_endpoint=url, retry_strategy=NO_RETRY)

        here = "Allow group {group} to %s in compartment id " + compartment
        owner = client(oci.email.EmailClient, "owners", here % "manage email-family")
        readers = client(oci.work_requests.WorkRequestClient, "readers", here % "read all-resources")
        outsiders = client(oci.work_requests.WorkRequestClient, "outsiders",
                           "Allow group {group} to read all-resources in compartment id " + sibling)

        made = owner.create_email_domain(oci.email.models.CreateEmailDomainDetails(
            compartment_id=compartment, name=f"{uuid.uuid4().hex[:8]}.example"))
        work = made.headers["opc-work-request-id"]
        enforce(url)

        request = readers.get_work_request(work).data
        assert request.status == "SUCCEEDED" and request.compartment_id == compartment
        assert request.resources[0].identifier == made.data.id
        assert readers.list_work_request_errors(work).data == []
        assert readers.list_work_request_logs(work).data == []
        for call in (outsiders.get_work_request, outsiders.list_work_request_errors,
                     outsiders.list_work_request_logs):
            with pytest.raises(oci.exceptions.ServiceError) as e:
                call(work)
            assert e.value.code == "NotAuthorizedOrNotFound"
        with pytest.raises(oci.exceptions.ServiceError) as e:
            readers.get_work_request("ocid1.workrequest.oc1..nothing")
        assert e.value.status == 404
