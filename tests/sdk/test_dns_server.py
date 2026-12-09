# verifies(L2): aws/route53: CreateHostedZone, GetHostedZone, ListHostedZones, DeleteHostedZone, ChangeResourceRecordSets, ListResourceRecordSets, GetChange
# verifies(L2): azure/dns: Zones_CreateOrUpdate, Zones_Get, Zones_Delete, RecordSets_CreateOrUpdate, RecordSets_Get, RecordSets_Delete
# verifies(L2): azure/privatedns: PrivateZones_CreateOrUpdate, PrivateZones_Get, PrivateZones_Delete, RecordSets_CreateOrUpdate, RecordSets_Get, RecordSets_Delete
# verifies(L2): gcp/dns: managedZones.create, managedZones.get, managedZones.delete, resourceRecordSets.create, resourceRecordSets.list, resourceRecordSets.delete, changes.create, changes.get
# verifies(L2): oci/dns: CreateZone, GetZone, DeleteZone, PatchZoneRecords, GetZoneRecords, UpdateRRSet, DeleteRRSet
# verifies(L2): ibm/dnssvcs: create_dnszone, get_dnszone, delete_dnszone, create_resource_record, list_resource_records, update_resource_record, delete_resource_record
import json
import random
import socket
import struct
import urllib.request

import boto3
import oci
import requests
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import ResourceControllerV2

TYPES = {"A": 1, "CNAME": 5, "MX": 15, "TXT": 16, "AAAA": 28, "SRV": 33}


def _name(d, p):
    labels = []
    while True:
        n = d[p]
        if n & 0xC0 == 0xC0:
            ptr = struct.unpack(">H", d[p:p + 2])[0] & 0x3FFF
            return ".".join(labels + [_name(d, ptr)[0]]).rstrip(".") + ".", p + 2
        p += 1
        if n == 0:
            return ".".join(labels) + ".", p
        labels.append(d[p:p + n].decode())
        p += n


def _wire(name, qtype):
    q = struct.pack(">HHHHHH", random.randint(0, 0xFFFF), 0x0100, 1, 0, 0, 0)
    for label in name.rstrip(".").split("."):
        q += bytes([len(label)]) + label.encode()
    return q + b"\0" + struct.pack(">HH", TYPES[qtype], 1)


def _parse(d):
    rcode = d[3] & 0xF
    an = struct.unpack(">H", d[6:8])[0]
    _, p = _name(d, 12)
    p += 4
    out = []
    for _ in range(an):
        name, p = _name(d, p)
        t, _, _, n = struct.unpack(">HHIH", d[p:p + 10])
        p += 10
        rd = d[p:p + n]
        if t == 1:
            v = socket.inet_ntop(socket.AF_INET, rd)
        elif t == 28:
            v = socket.inet_ntop(socket.AF_INET6, rd)
        elif t == 5:
            v = _name(d, p)[0]
        elif t == 15:
            v = f"{struct.unpack('>H', rd[:2])[0]} {_name(d, p + 2)[0]}"
        elif t == 16:
            v = rd[1:1 + rd[0]].decode()
        else:
            v = rd.hex()
        out.append((name, t, v))
        p += n
    return rcode, out


def query(port, name, qtype="A", tcp=False):
    msg = _wire(name, qtype)
    if tcp:
        with socket.create_connection(("127.0.0.1", port), timeout=5) as s:
            s.sendall(struct.pack(">H", len(msg)) + msg)
            n = struct.unpack(">H", s.recv(2))[0]
            data = b""
            while len(data) < n:
                data += s.recv(n - len(data))
    else:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
            s.settimeout(5)
            s.sendto(msg, ("127.0.0.1", port))
            data = s.recv(4096)
    return _parse(data)


def values(port, name, qtype="A", tcp=False):
    rcode, answers = query(port, name, qtype, tcp)
    assert rcode == 0, rcode
    return sorted(v for n, t, v in answers if t == TYPES[qtype])


def dns_port(mcle):
    return json.load(urllib.request.urlopen(f"{mcle}/_mcle/info"))["ports"]["dns"]


def test_route53_records_resolve(mcle):
    port = dns_port(mcle)
    r53 = boto3.client("route53", endpoint_url=mcle, region_name="us-east-1",
                       aws_access_key_id="test", aws_secret_access_key="test")
    zone = r53.create_hosted_zone(Name="shop.test", CallerReference="dns-1")["HostedZone"]["Id"]
    assert r53.get_hosted_zone(Id=zone)["HostedZone"]["Name"] == "shop.test."
    assert any(z["Id"] == zone for z in r53.list_hosted_zones()["HostedZones"])

    def change(action, rr):
        resp = r53.change_resource_record_sets(HostedZoneId=zone, ChangeBatch={"Changes": [
            {"Action": action, "ResourceRecordSet": rr}]})
        return resp["ChangeInfo"]["Id"]

    chg_id = change("CREATE", {"Name": "www.shop.test", "Type": "A", "TTL": 60,
                               "ResourceRecords": [{"Value": "10.0.0.1"}, {"Value": "10.0.0.2"}]})
    assert r53.get_change(Id=chg_id)["ChangeInfo"]["Status"] == "INSYNC"
    assert any(r["Name"] == "www.shop.test." for r in r53.list_resource_record_sets(HostedZoneId=zone)["ResourceRecordSets"])
    change("CREATE", {"Name": "api.shop.test", "Type": "CNAME", "TTL": 60, "ResourceRecords": [{"Value": "www.shop.test"}]})
    change("CREATE", {"Name": "shop.test", "Type": "MX", "TTL": 60, "ResourceRecords": [{"Value": "10 mail.shop.test"}]})
    change("CREATE", {"Name": "shop.test", "Type": "TXT", "TTL": 60, "ResourceRecords": [{"Value": '"v=spf1 -all"'}]})
    change("CREATE", {"Name": "*.apps.shop.test", "Type": "AAAA", "TTL": 60, "ResourceRecords": [{"Value": "2001:db8::1"}]})

    assert values(port, "www.shop.test") == ["10.0.0.1", "10.0.0.2"]
    assert values(port, "WWW.Shop.Test", tcp=True) == ["10.0.0.1", "10.0.0.2"]
    rcode, answers = query(port, "api.shop.test")
    assert [(t, v) for _, t, v in answers] == [(5, "www.shop.test."), (1, "10.0.0.1"), (1, "10.0.0.2")]
    assert values(port, "shop.test", "MX") == ["10 mail.shop.test."]
    assert values(port, "shop.test", "TXT") == ["v=spf1 -all"]
    assert values(port, "svc.apps.shop.test", "AAAA") == ["2001:db8::1"]
    assert query(port, "missing.shop.test")[0] == 3
    assert query(port, "example.invalid")[0] == 5
    assert values(port, "anything.localhost") == ["127.0.0.1"]

    change("UPSERT", {"Name": "www.shop.test", "Type": "A", "TTL": 60, "ResourceRecords": [{"Value": "10.0.0.3"}]})
    assert values(port, "www.shop.test") == ["10.0.0.3"]
    change("DELETE", {"Name": "www.shop.test", "Type": "A", "TTL": 60, "ResourceRecords": [{"Value": "10.0.0.3"}]})
    assert query(port, "www.shop.test")[0] == 3
    for name, rtype, val in [
        ("api.shop.test", "CNAME", "www.shop.test"),
        ("shop.test", "MX", "10 mail.shop.test"),
        ("shop.test", "TXT", '"v=spf1 -all"'),
        ("*.apps.shop.test", "AAAA", "2001:db8::1"),
    ]:
        change("DELETE", {"Name": name, "Type": rtype, "TTL": 60, "ResourceRecords": [{"Value": val}]})
    r53.delete_hosted_zone(Id=zone)
    assert query(port, "shop.test", "TXT")[0] == 5


def test_other_clouds_resolve(mcle, tmp_path):
    port = dns_port(mcle)

    # Azure DNS over ARM.
    arm = f"{mcle}/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg/providers/Microsoft.Network"
    h = {"Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0.", "x-ms-client-request-id": "1"}
    v = {"api-version": "2018-05-01"}
    assert requests.put(f"{arm}/dnsZones/azure.test", params=v, headers=h, json={"location": "global"}).ok
    assert requests.get(f"{arm}/dnsZones/azure.test", params=v, headers=h).ok
    r = requests.put(f"{arm}/dnsZones/azure.test/A/web", params=v, headers=h,
                     json={"properties": {"TTL": 60, "ARecords": [{"ipv4Address": "10.1.0.1"}]}})
    assert r.ok, r.text
    assert requests.get(f"{arm}/dnsZones/azure.test/A/web", params=v, headers=h).ok
    assert values(port, "web.azure.test") == ["10.1.0.1"]
    assert requests.delete(f"{arm}/dnsZones/azure.test/A/web", params=v, headers=h).ok
    assert query(port, "web.azure.test")[0] == 3
    assert requests.delete(f"{arm}/dnsZones/azure.test", params=v, headers=h).ok
    assert query(port, "web.azure.test")[0] == 5

    pv = {"api-version": "2020-06-01"}
    assert requests.put(f"{arm}/privateDnsZones/internal.azure.test", params=pv, headers=h, json={"location": "global"}).ok
    assert requests.get(f"{arm}/privateDnsZones/internal.azure.test", params=pv, headers=h).ok
    r = requests.put(f"{arm}/privateDnsZones/internal.azure.test/A/db", params=pv, headers=h,
                     json={"properties": {"ttl": 60, "aRecords": [{"ipv4Address": "10.1.1.1"}]}})
    assert r.ok, r.text
    assert requests.get(f"{arm}/privateDnsZones/internal.azure.test/A/db", params=pv, headers=h).ok
    assert values(port, "db.internal.azure.test") == ["10.1.1.1"]
    assert requests.delete(f"{arm}/privateDnsZones/internal.azure.test/A/db", params=pv, headers=h).ok
    assert query(port, "db.internal.azure.test")[0] == 3
    assert requests.delete(f"{arm}/privateDnsZones/internal.azure.test", params=pv, headers=h).ok
    assert query(port, "db.internal.azure.test")[0] == 5

    # Cloud DNS over its JSON API.
    g = f"{mcle}/dns/v1/projects/p1/managedZones"
    gh = {"Authorization": "Bearer ya29.test"}
    r = requests.post(g, headers=gh, json={"name": "gz", "dnsName": "gcp.test.", "description": ""})
    assert r.ok, r.text
    assert requests.get(f"{g}/gz", headers=gh).ok
    r = requests.post(f"{g}/gz/changes", headers=gh, json={"additions": [
        {"name": "svc.gcp.test.", "type": "A", "ttl": 60, "rrdatas": ["10.2.0.1"]}]})
    assert r.ok, r.text
    chg = r.json()["id"]
    assert requests.get(f"{g}/gz/changes/{chg}", headers=gh).ok
    assert values(port, "svc.gcp.test") == ["10.2.0.1"]
    r = requests.post(f"{g}/gz/rrsets", headers=gh,
                      json={"name": "api.gcp.test.", "type": "A", "ttl": 60, "rrdatas": ["10.2.0.2"]})
    assert r.ok, r.text
    assert requests.get(f"{g}/gz/rrsets", headers=gh).ok
    assert values(port, "api.gcp.test") == ["10.2.0.2"]
    assert requests.delete(f"{g}/gz/rrsets/api.gcp.test./A", headers=gh).ok
    assert query(port, "api.gcp.test")[0] == 3
    assert requests.delete(f"{g}/gz/rrsets/svc.gcp.test./A", headers=gh).ok
    assert requests.delete(f"{g}/gz", headers=gh).ok
    assert query(port, "svc.gcp.test")[0] == 5

    # OCI DNS through the SDK.
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    fp = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
    cfg = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
           "fingerprint": fp, "key_file": str(key_file)}
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], fp, str(key_file))
    dns = oci.dns.DnsClient(cfg, signer=signer, service_endpoint=mcle)
    dns.create_zone(oci.dns.models.CreateZoneDetails(name="oci.test", zone_type="PRIMARY",
                                                     compartment_id=cfg["tenancy"]))
    assert dns.get_zone("oci.test").data.name == "oci.test"
    dns.patch_zone_records("oci.test", oci.dns.models.PatchZoneRecordsDetails(items=[
        oci.dns.models.RecordOperation(operation="ADD", domain="app.oci.test", rtype="A", rdata="10.3.0.1", ttl=60)]))
    assert values(port, "app.oci.test") == ["10.3.0.1"]
    assert dns.get_zone_records("oci.test").data.items
    dns.update_rr_set("oci.test", "app.oci.test", "A", oci.dns.models.UpdateRRSetDetails(items=[
        oci.dns.models.RecordDetails(domain="app.oci.test", rtype="A", rdata="10.3.0.2", ttl=60)]))
    assert values(port, "app.oci.test") == ["10.3.0.2"]
    dns.delete_rr_set("oci.test", "app.oci.test", "A")
    assert query(port, "app.oci.test")[0] == 3
    dns.delete_zone("oci.test")
    assert query(port, "app.oci.test")[0] == 5

    # IBM DNS Services.
    auth = IAMAuthenticator("any-api-key", url=mcle)
    rc = ResourceControllerV2(authenticator=auth)
    rc.set_service_url(mcle)
    guid = rc.create_resource_instance(name="dns", target="global", resource_group="rg1",
                                       resource_plan_id="dns-svcs-standard-dns").get_result()["guid"]
    ih = {"Authorization": f"Bearer {auth.token_manager.get_token()}", "Host": "api.dns-svcs.cloud.ibm.com"}
    base = f"{mcle}/v1/instances/{guid}/dnszones"
    r = requests.post(base, headers=ih, json={"name": "ibm.test"})
    assert r.ok, r.text
    zid = r.json()["id"]
    assert requests.get(f"{base}/{zid}", headers=ih).ok
    r = requests.post(f"{base}/{zid}/resource_records", headers=ih,
                      json={"name": "vm", "type": "A", "ttl": 60, "rdata": {"ip": "10.4.0.1"}})
    assert r.ok, r.text
    rid = r.json()["id"]
    assert requests.get(f"{base}/{zid}/resource_records", headers=ih).ok
    assert values(port, "vm.ibm.test") == ["10.4.0.1"]
    r = requests.put(f"{base}/{zid}/resource_records/{rid}", headers=ih,
                     json={"name": "vm", "type": "A", "ttl": 60, "rdata": {"ip": "10.4.0.2"}})
    assert r.ok, r.text
    assert values(port, "vm.ibm.test") == ["10.4.0.2"]
    assert requests.delete(f"{base}/{zid}/resource_records/{rid}", headers=ih).ok
    assert query(port, "vm.ibm.test")[0] == 3
    assert requests.delete(f"{base}/{zid}", headers=ih).ok
    assert query(port, "vm.ibm.test")[0] == 5
