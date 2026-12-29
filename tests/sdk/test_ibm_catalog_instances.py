# verifies(L2): ibm/resourcecontroller: create_resource_instance, create_resource_key
"""Cloudant and Monitoring instances can be provisioned by their catalog plans, and database
credentials name a database that exists on a server of your own."""
import pytest
import requests
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import ResourceControllerV2

from conftest import start
from test_ibm_iam_resources import ACCOUNT, bearer, ok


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


def test_db2_instances_are_records_without_credentials(mcle):
    rc = controller(mcle)
    instance = create(rc, "dashdb-for-transactions-performance")
    assert (instance["resource_id"], instance["state"]) == ("dashdb-for-transactions", "active")
    assert rc.get_resource_instance(id=instance["guid"]).get_result()["crn"] == instance["crn"]
    with pytest.raises(ApiException) as refused:
        rc.create_resource_key(name="db2-key", source=instance["crn"])
    assert refused.value.status_code == 400 and "no Db2 server" in refused.value.message
    rc.delete_resource_instance(id=instance["guid"])


def test_db2_instance_permissions_under_enforce():
    for url in start():
        admin = bearer(url, "admin-key")
        sid = ok(requests.post(f"{url}/v1/serviceids/", headers=admin,
                               json={"account_id": ACCOUNT, "name": "db2"})).json()
        key = ok(requests.post(f"{url}/v1/apikeys", headers=admin,
                               json={"name": "db2", "iam_id": sid["iam_id"], "account_id": ACCOUNT})).json()["apikey"]
        rc = controller(url)
        db2 = create(rc, "dashdb-for-transactions-standard")
        other = create(rc, "cloudantnosqldb-standard")
        ok(requests.post(f"{url}/v1/policies", headers=admin, json={
            "type": "access", "subjects": [{"attributes": [{"name": "iam_id", "value": sid["iam_id"]}]}],
            "roles": [{"role_id": "crn:v1:bluemix:public:iam::::role:Viewer"}],
            "resources": [{"attributes": [{"name": "accountId", "value": ACCOUNT},
                                          {"name": "serviceName", "value": "resource-controller"},
                                          {"name": "serviceInstance", "value": db2["guid"]}]}]}))
        ok(requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"}))
        rc = ResourceControllerV2(authenticator=IAMAuthenticator(key, url=url))
        rc.set_service_url(url)
        assert rc.get_resource_instance(id=db2["guid"]).get_result()["name"] == db2["name"]
        for call in (lambda: rc.get_resource_instance(id=other["guid"]),
                     lambda: rc.delete_resource_instance(id=db2["guid"])):
            with pytest.raises(ApiException) as refused:
                call()
            assert refused.value.status_code == 403
