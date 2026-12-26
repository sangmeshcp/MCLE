# verifies(L2): ibm/resourcecontroller: create_resource_instance, create_resource_key
"""Cloudant and Monitoring instances can be provisioned by their catalog plans, and database
credentials name a database that exists on a server of your own."""
import pytest
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import ResourceControllerV2

from conftest import start


def controller(url):
    rc = ResourceControllerV2(authenticator=IAMAuthenticator("any-api-key", url=url))
    rc.set_service_url(url)
    return rc


def create(rc, plan):
    return rc.create_resource_instance(name=plan, target="us-south", resource_group="default",
                                       resource_plan_id=plan).get_result()


def test_cloudant_and_monitoring_instances(mcle):
    rc = controller(mcle)
    cloudant = create(rc, "cloudantnosqldb-standard")
    assert cloudant["resource_id"] == "cloudantnosqldb"
    host = cloudant["extensions"]["endpoints"]["public"]
    assert host == f"{cloudant['guid']}-bluemix.cloudantnosqldb.appdomain.cloud"
    assert create(rc, "sysdig-monitor-graduated-tier")["resource_id"] == "sysdig-monitor"


@pytest.fixture(scope="module")
def external():
    yield from start({"MCLE_EXTERNAL_POSTGRES_URL": "postgres://me:pw@127.0.0.1:5432/appdb"})


def test_credentials_name_the_external_database(external):
    rc = controller(external)
    instance = create(rc, "databases-for-postgresql-standard")
    key = rc.create_resource_key(name="k", source=instance["crn"]).get_result()
    postgres = key["credentials"]["connection"]["postgres"]
    assert postgres["path"] == "/appdb" and postgres["database"] == "appdb"
    assert "dbname=appdb" in postgres["composed"][0] or postgres["composed"][0].endswith("/appdb?sslmode=disable")
