# verifies(L2): gcp/dns: managedZones.create, managedZones.get, managedZones.list, managedZones.patch, managedZones.update, managedZones.delete
# verifies(L2): gcp/dns: resourceRecordSets.create, resourceRecordSets.get, resourceRecordSets.list, resourceRecordSets.patch, resourceRecordSets.delete
# verifies(L2): gcp/dns: changes.create, changes.get, changes.list
"""Cloud DNS through the discovery client built from the vendored dns/v1 document."""
import pathlib
import uuid

import httplib2
import pytest
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

SPECS = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api"


@pytest.fixture
def dns(mcle):
    doc = (SPECS / "dns.v1.json").read_text()
    return build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": mcle + "/"})


def status(call):
    with pytest.raises(HttpError) as e:
        call.execute()
    return e.value.resp.status, e.value.error_details if hasattr(e.value, "error_details") else None


def test_zone_lifecycle(dns):
    project = "p" + uuid.uuid4().hex[:8]
    zones = dns.managedZones()
    z = zones.create(project=project, body={"name": "main", "dnsName": "example.test.", "description": "d"}).execute()
    assert z["kind"] == "dns#managedZone" and z["visibility"] == "public" and len(z["nameServers"]) == 4
    assert zones.get(project=project, managedZone="main").execute()["id"] == z["id"]
    assert status(zones.create(project=project, body={"name": "main", "dnsName": "example.test."}))[0] == 409
    assert status(zones.create(project=project, body={"name": "bad", "dnsName": "no-trailing-dot"}))[0] == 400
    zones.create(project=project, body={"name": "other", "dnsName": "other.test."}).execute()

    listed = zones.list(project=project).execute()["managedZones"]
    assert sorted(m["name"] for m in listed) == ["main", "other"]
    only = zones.list(project=project, dnsName="other.test.").execute()["managedZones"]
    assert [m["name"] for m in only] == ["other"]

    assert zones.patch(project=project, managedZone="main", body={"description": "patched"}).execute()["status"] == "done"
    assert zones.get(project=project, managedZone="main").execute()["description"] == "patched"
    zones.update(project=project, managedZone="main", body={"description": "replaced", "labels": {"env": "ci"}}).execute()
    got = zones.get(project=project, managedZone="main").execute()
    assert got["description"] == "replaced" and got["labels"] == {"env": "ci"} and got["dnsName"] == "example.test."

    assert zones.delete(project=project, managedZone="other").execute() in ("", None, {})
    assert status(zones.get(project=project, managedZone="other"))[0] == 404


def test_record_sets_and_changes(dns):
    project = "p" + uuid.uuid4().hex[:8]
    zones, rrsets, changes = dns.managedZones(), dns.resourceRecordSets(), dns.changes()
    zones.create(project=project, body={"name": "z", "dnsName": "example.test."}).execute()

    seeded = rrsets.list(project=project, managedZone="z").execute()["rrsets"]
    assert sorted(r["type"] for r in seeded) == ["NS", "SOA"]

    rrsets.create(project=project, managedZone="z", body={
        "name": "www.example.test.", "type": "A", "ttl": 60, "rrdatas": ["192.0.2.1"]}).execute()
    assert status(rrsets.create(project=project, managedZone="z", body={
        "name": "www.example.test.", "type": "A", "ttl": 60, "rrdatas": ["192.0.2.1"]}))[0] == 409
    got = rrsets.get(project=project, managedZone="z", name="www.example.test.", type="A").execute()
    assert got["rrdatas"] == ["192.0.2.1"] and got["ttl"] == 60
    rrsets.patch(project=project, managedZone="z", name="www.example.test.", type="A",
                 body={"ttl": 120, "rrdatas": ["192.0.2.1", "192.0.2.2"]}).execute()
    got = rrsets.get(project=project, managedZone="z", name="www.example.test.", type="A").execute()
    assert got["ttl"] == 120 and got["rrdatas"] == ["192.0.2.1", "192.0.2.2"]
    only_a = rrsets.list(project=project, managedZone="z", type="A").execute()["rrsets"]
    assert [r["name"] for r in only_a] == ["www.example.test."]

    change = changes.create(project=project, managedZone="z", body={
        "additions": [{"name": "api.example.test.", "type": "CNAME", "ttl": 300, "rrdatas": ["www.example.test."]}],
        "deletions": [got]}).execute()
    assert change["kind"] == "dns#change" and change["status"] == "done"
    assert changes.get(project=project, managedZone="z", changeId=change["id"]).execute()["id"] == change["id"]
    assert [c["id"] for c in changes.list(project=project, managedZone="z").execute()["changes"]] == [change["id"]]
    assert status(rrsets.get(project=project, managedZone="z", name="www.example.test.", type="A"))[0] == 404
    assert status(changes.create(project=project, managedZone="z", body={
        "deletions": [{"name": "missing.example.test.", "type": "A", "ttl": 60, "rrdatas": ["192.0.2.9"]}]}))[0] == 404
    assert status(changes.get(project=project, managedZone="z", changeId="999"))[0] == 404

    assert status(zones.delete(project=project, managedZone="z"))[0] == 409
    rrsets.delete(project=project, managedZone="z", name="api.example.test.", type="CNAME").execute()
    zones.delete(project=project, managedZone="z").execute()
    assert status(zones.get(project=project, managedZone="z"))[0] == 404
