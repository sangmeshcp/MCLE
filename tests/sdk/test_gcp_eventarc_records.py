# verifies(L2): gcp/eventarc: projects.locations.channels.create, projects.locations.channels.get, projects.locations.channels.list, projects.locations.channels.patch, projects.locations.channels.delete
# verifies(L2): gcp/eventarc: projects.locations.channelConnections.create, projects.locations.channelConnections.get, projects.locations.channelConnections.list, projects.locations.channelConnections.delete
# verifies(L2): gcp/eventarc: projects.locations.messageBuses.create, projects.locations.messageBuses.get, projects.locations.messageBuses.list, projects.locations.messageBuses.patch, projects.locations.messageBuses.delete
# verifies(L2): gcp/eventarc: projects.locations.pipelines.create, projects.locations.pipelines.get, projects.locations.pipelines.list, projects.locations.pipelines.patch, projects.locations.pipelines.delete
# verifies(L2): gcp/eventarc: projects.locations.enrollments.create, projects.locations.enrollments.get, projects.locations.enrollments.list, projects.locations.enrollments.patch, projects.locations.enrollments.delete
# verifies(L2): gcp/eventarc: projects.locations.googleApiSources.create, projects.locations.googleApiSources.get, projects.locations.googleApiSources.list, projects.locations.googleApiSources.patch, projects.locations.googleApiSources.delete
# verifies(L2): gcp/eventarc: projects.locations.channels.getIamPolicy, projects.locations.channels.setIamPolicy, projects.locations.channels.testIamPermissions
# verifies(L2): gcp/eventarc: projects.locations.triggers.getIamPolicy, projects.locations.triggers.setIamPolicy, projects.locations.triggers.testIamPermissions
# verifies(L2): gcp/eventarc: projects.locations.channelConnections.getIamPolicy, projects.locations.channelConnections.setIamPolicy, projects.locations.channelConnections.testIamPermissions
# verifies(L2): gcp/eventarc: projects.locations.messageBuses.getIamPolicy, projects.locations.messageBuses.setIamPolicy, projects.locations.messageBuses.testIamPermissions
# verifies(L2): gcp/eventarc: projects.locations.pipelines.getIamPolicy, projects.locations.pipelines.setIamPolicy, projects.locations.pipelines.testIamPermissions
# verifies(L2): gcp/eventarc: projects.locations.enrollments.getIamPolicy, projects.locations.enrollments.setIamPolicy, projects.locations.enrollments.testIamPermissions
# verifies(L2): gcp/eventarc: projects.locations.googleApiSources.getIamPolicy, projects.locations.googleApiSources.setIamPolicy, projects.locations.googleApiSources.testIamPermissions
# verifies(L2): gcp/eventarc: projects.locations.getGoogleChannelConfig, projects.locations.updateGoogleChannelConfig
# verifies(L2): gcp/servicenetworking: services.projects.global.networks.peeredDnsDomains.create, services.projects.global.networks.peeredDnsDomains.list, services.projects.global.networks.peeredDnsDomains.delete
# verifies(L2): gcp/servicenetworking: services.enableVpcServiceControls, services.disableVpcServiceControls, services.projects.global.networks.getVpcServiceControls
import pathlib
import uuid

import httplib2
import pytest
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError


SPECS = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api"


def api(name, url):
    # The vendored document: the oldest supported client bundles an older one.
    doc = (SPECS / f"{name}.v1.json").read_text()
    return build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": url + "/"})


def status(call):
    with pytest.raises(HttpError) as e:
        call.execute()
    return e.value.resp.status


@pytest.mark.parametrize("collection, id_field, patchable", [
    ("channels", "channelId", True), ("channelConnections", "channelConnectionId", False),
    ("messageBuses", "messageBusId", True), ("pipelines", "pipelineId", True),
    ("enrollments", "enrollmentId", True), ("googleApiSources", "googleApiSourceId", True),
])
def test_records_and_policies(mcle, collection, id_field, patchable):
    parent = f"projects/ev-{uuid.uuid4().hex[:8]}/locations/us-central1"
    res = getattr(api("eventarc", mcle).projects().locations(), collection)()
    name = f"{parent}/{collection}/one"
    made = res.create(parent=parent, body={}, **{id_field: "one"}).execute()
    assert made["done"] and made["response"]["name"] == name
    assert res.get(name=name).execute()["name"] == name
    assert [r["name"] for r in res.list(parent=parent).execute()[collection]] == [name]
    if patchable:
        res.patch(name=name, updateMask="labels", body={"labels": {"a": "b"}}).execute()
        assert res.get(name=name).execute()["labels"] == {"a": "b"}
    policy = {"bindings": [{"role": "roles/owner", "members": ["allUsers"]}]}
    res.setIamPolicy(resource=name, body={"policy": policy}).execute()
    assert res.getIamPolicy(resource=name).execute()["bindings"] == policy["bindings"]
    asked = {"permissions": ["eventarc.channels.get"]}
    assert res.testIamPermissions(resource=name, body=asked).execute()["permissions"]
    assert res.delete(name=name).execute()["done"]
    assert status(res.get(name=name)) == 404


def test_trigger_policy_and_channel_config(mcle):
    locations = api("eventarc", mcle).projects().locations()
    parent = f"projects/ev-{uuid.uuid4().hex[:8]}/locations/us-central1"
    missing = f"{parent}/triggers/none"
    for call in (locations.triggers().getIamPolicy(resource=missing),
                 locations.triggers().setIamPolicy(resource=missing, body={"policy": {}}),
                 locations.triggers().testIamPermissions(resource=missing, body={"permissions": []})):
        assert status(call) == 404
    name = f"{parent}/googleChannelConfig"
    assert locations.getGoogleChannelConfig(name=name).execute() == {"name": name}
    key = "projects/p/locations/us-central1/keyRings/r/cryptoKeys/k"
    locations.updateGoogleChannelConfig(name=name, updateMask="cryptoKeyName", body={"cryptoKeyName": key}).execute()
    assert locations.getGoogleChannelConfig(name=name).execute()["cryptoKeyName"] == key


def test_peered_domains_and_vpc_sc(mcle):
    sn = api("servicenetworking", mcle)
    project = "sn-" + uuid.uuid4().hex[:8]
    service = "services/servicenetworking.googleapis.com"
    network = f"projects/{project}/global/networks/default"
    sn.services().connections().create(parent=service, body={"network": network, "reservedPeeringRanges": ["r"]}).execute()
    networks = sn.services().projects().global_().networks()
    domains = networks.peeredDnsDomains()
    parent = f"{service}/projects/{project}/global/networks/default"
    body = {"name": "corp", "dnsSuffix": "corp.example.com."}
    assert domains.create(parent=parent, body=body).execute()["done"]
    assert status(domains.create(parent=parent, body=body)) == 409
    assert status(domains.create(parent=parent, body={"name": "x", "dnsSuffix": "nodot"})) == 400
    assert domains.list(parent=parent).execute()["peeredDnsDomains"] == [body]
    assert domains.delete(name=f"{parent}/peeredDnsDomains/corp").execute()["done"]
    assert not domains.list(parent=parent).execute().get("peeredDnsDomains")

    consumer = {"consumerNetwork": network}
    sn.services().enableVpcServiceControls(parent=service, body=consumer).execute()
    assert networks.getVpcServiceControls(name=parent).execute() == {"enabled": True}
    sn.services().disableVpcServiceControls(parent=service, body=consumer).execute()
    assert networks.getVpcServiceControls(name=parent).execute() == {"enabled": False}
