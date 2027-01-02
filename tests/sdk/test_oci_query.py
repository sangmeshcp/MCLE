# verifies(L2): oci/query: SearchResources
"""OCI Search with the OCI SDK."""
import uuid

import oci
import pytest
import requests
from conftest import start
from test_oci_iam import TENANCY, signer
from test_oci_iam_compartments import Tenant, enforce

M = oci.resource_search.models
AD = "Uocm:US-ASHBURN-AD-1"
NO_RETRY = oci.retry.NoneRetryStrategy()


def clients(cfg, sig, url):
    kw = dict(signer=sig, service_endpoint=url, retry_strategy=NO_RETRY)
    return {"search": oci.resource_search.ResourceSearchClient(cfg, **kw),
            "net": oci.core.VirtualNetworkClient(cfg, **kw),
            "files": oci.file_storage.FileStorageClient(cfg, **kw),
            "ons": oci.ons.NotificationControlPlaneClient(cfg, **kw)}


def structured(search, query, **kw):
    return search.search_resources(M.StructuredSearchDetails(query=query), **kw)


def seed(c, comp):
    vcn = c["net"].create_vcn(oci.core.models.CreateVcnDetails(
        compartment_id=comp, cidr_block="10.0.0.0/16", display_name="web-net", freeform_tags={"env": "prod"})).data
    fs = c["files"].create_file_system(oci.file_storage.models.CreateFileSystemDetails(
        compartment_id=comp, availability_domain=AD, display_name="web-files")).data
    topic = c["ons"].create_topic(oci.ons.models.CreateTopicDetails(compartment_id=comp, name="alerts")).data
    return vcn, fs, topic


def test_structured_and_free_text(mcle, tmp_path):
    c = clients(*signer(tmp_path, "ocid1.user.oc1..admin"), mcle)
    comp = "ocid1.compartment.oc1.." + uuid.uuid4().hex[:8]
    vcn, fs, topic = seed(c, comp)
    search = c["search"]
    mine = f"where compartmentId = '{comp}'"

    found = {r.resource_type: r for r in structured(search, f"query all resources {mine}").data.items}
    assert set(found) == {"Vcn", "FileSystem", "OnsTopic"}, found
    assert (found["Vcn"].identifier, found["Vcn"].display_name, found["Vcn"].freeform_tags) == (
        vcn.id, "web-net", {"env": "prod"})
    assert found["FileSystem"].availability_domain == AD and found["OnsTopic"].identifier == topic.topic_id

    def ids(query):
        return sorted(r.identifier for r in structured(search, query).data.items)

    assert ids(f"query vcn resources {mine}") == [vcn.id]
    assert ids(f"query all resources where (compartmentId = '{comp}' && displayName =~ 'WEB')") == sorted(
        [vcn.id, fs.id])
    assert ids(f"query all resources where compartmentId = '{comp}' && freeformTags.key = 'env'") == [vcn.id]
    assert ids(f"query vcn, filesystem resources where identifier != '{vcn.id}' && compartmentId = '{comp}'") == [fs.id]
    page = structured(search, f"query all resources {mine}", limit=2)
    assert len(page.data.items) == 2
    rest = structured(search, f"query all resources {mine}", limit=2, page=page.next_page)
    assert len(rest.data.items) == 1
    text = search.search_resources(M.FreeTextSearchDetails(text="web-fi")).data.items
    assert fs.id in [r.identifier for r in text]

    for bad in ("query all resources sorted by timeCreated", "query bucket resources",
                "query all resources where displayName = 'a' || displayName = 'b'"):
        with pytest.raises(oci.exceptions.ServiceError) as e:
            structured(search, bad)
        assert (e.value.status, e.value.code) == (400, "InvalidParameter")


def test_only_what_the_caller_may_see(tmp_path):
    for url in start():
        tenant = Tenant(url, tmp_path)
        seen, hidden = tenant.compartment(TENANCY, "seen"), tenant.compartment(TENANCY, "hidden")
        admin = clients(tenant.cfg, tenant.admin, url)
        shown = seed(admin, seen)[0]
        seed(admin, hidden)
        reader = clients(*tenant.principal(
            "readers", "Allow group {group} to inspect vcns in compartment seen"), url)
        enforce(url)
        assert [r.identifier for r in structured(reader["search"], "query all resources").data.items] == [shown.id]


def test_every_type_is_found(mcle, tmp_path):
    cfg, sig = signer(tmp_path, "ocid1.user.oc1..admin")
    c = clients(cfg, sig, mcle)
    comp = "ocid1.compartment.oc1.." + uuid.uuid4().hex[:8]

    def make(path, body):
        made = requests.post(f"{mcle}{path}", json={"compartmentId": comp, **body}, auth=sig, timeout=30)
        assert made.status_code < 300, (path, made.text)
        return made.json() if made.text else {}

    vcn = c["net"].create_vcn(oci.core.models.CreateVcnDetails(compartment_id=comp, cidr_block="10.0.0.0/16")).data.id
    subnet = make("/20160918/subnets", {"vcnId": vcn, "cidrBlock": "10.0.1.0/24"})["id"]
    image = requests.get(f"{mcle}/20160918/images", params={"compartmentId": comp}, auth=sig, timeout=30).json()[0]
    make("/20160918/instances", {"availabilityDomain": AD, "shape": "VM.Standard.E4.Flex", "subnetId": subnet,
                                 "imageId": image["id"]})
    make("/20160918/volumes", {"availabilityDomain": AD})
    make("/20181201/applications", {"displayName": "app", "subnetIds": [subnet]})
    make("/20180418/streams", {"name": "events", "partitions": 1})
    make("/20180608/vaults", {"displayName": "v", "vaultType": "DEFAULT"})
    make("/20200531/logGroups", {"displayName": "logs"})
    make("/20180222/clusters", {"name": "k", "vcnId": vcn, "kubernetesVersion": "v1.31.10"})
    make("/20170115/loadBalancers", {"displayName": "lb", "shapeName": "flexible", "subnetIds": [subnet],
                                     "shapeDetails": {"minimumBandwidthInMbps": 10, "maximumBandwidthInMbps": 10}})
    make("/20160918/autonomousDatabases", {"dbName": "adb", "adminPassword": "Aa1_long_password", "cpuCoreCount": 1,
                                           "dataStorageSizeInTBs": 1})
    make("/20171215/mountTargets", {"availabilityDomain": AD, "subnetId": subnet})
    items = structured(c["search"], f"query all resources where compartmentId = '{comp}'").data.items
    assert {r.resource_type for r in items} == {
        "Vcn", "Subnet", "Instance", "Volume", "FunctionsApplication", "Stream", "Vault", "LogGroup",
        "ClustersCluster", "LoadBalancer", "AutonomousDatabase", "MountTarget"}
