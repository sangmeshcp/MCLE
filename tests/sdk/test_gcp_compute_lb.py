# verifies(L2): gcp/compute: snapshots.insert, snapshots.get, snapshots.list, snapshots.delete, snapshots.setLabels, images.insert
# verifies(L2): gcp/compute: images.list, images.patch, images.delete, images.setLabels, healthChecks.insert, healthChecks.get
# verifies(L2): gcp/compute: healthChecks.list, healthChecks.patch, healthChecks.update, healthChecks.delete, regionHealthChecks.insert, regionHealthChecks.get
# verifies(L2): gcp/compute: regionHealthChecks.list, regionHealthChecks.patch, regionHealthChecks.update, regionHealthChecks.delete, backendServices.insert, backendServices.get
# verifies(L2): gcp/compute: backendServices.list, backendServices.patch, backendServices.update, backendServices.delete, regionBackendServices.insert, regionBackendServices.get
# verifies(L2): gcp/compute: regionBackendServices.list, regionBackendServices.patch, regionBackendServices.update, regionBackendServices.delete, urlMaps.insert, urlMaps.get
# verifies(L2): gcp/compute: urlMaps.list, urlMaps.patch, urlMaps.update, urlMaps.delete, urlMaps.invalidateCache, targetHttpProxies.insert
# verifies(L2): gcp/compute: targetHttpProxies.get, targetHttpProxies.list, targetHttpProxies.patch, targetHttpProxies.delete, targetHttpProxies.setUrlMap, targetHttpsProxies.insert
# verifies(L2): gcp/compute: targetHttpsProxies.get, targetHttpsProxies.list, targetHttpsProxies.patch, targetHttpsProxies.delete, targetHttpsProxies.setUrlMap, targetHttpsProxies.setSslCertificates
# verifies(L2): gcp/compute: sslCertificates.insert, sslCertificates.get, sslCertificates.list, sslCertificates.delete, globalForwardingRules.insert, globalForwardingRules.get
# verifies(L2): gcp/compute: globalForwardingRules.list, globalForwardingRules.patch, globalForwardingRules.delete, globalForwardingRules.setTarget, globalForwardingRules.setLabels, forwardingRules.insert
# verifies(L2): gcp/compute: forwardingRules.get, forwardingRules.list, forwardingRules.patch, forwardingRules.delete, forwardingRules.setTarget, forwardingRules.setLabels
# verifies(L2): gcp/compute: routes.insert, routes.get, routes.list, routes.delete, instanceGroups.insert, instanceGroups.get
# verifies(L2): gcp/compute: instanceGroups.list, instanceGroups.delete, instanceGroups.addInstances, instanceGroups.removeInstances, instanceGroups.listInstances, instanceGroups.setNamedPorts
# verifies(L2): gcp/compute: autoscalers.insert, autoscalers.get, autoscalers.list, autoscalers.patch, autoscalers.update, autoscalers.delete
# verifies(L2): gcp/compute: disks.createSnapshot, instanceGroupManagers.resize, instanceGroupManagers.setInstanceTemplate
"""Snapshots, images, instance groups and the load balancing chain through google-cloud-compute."""
import uuid

import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import compute_v1 as c

Z = "us-central1-a"
R = "us-central1"


def mk(cls, url):
    return cls(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=url))


@pytest.fixture
def project():
    return "p" + uuid.uuid4().hex[:8]


def names(items):
    return sorted(i.name for i in items)


def test_snapshots_and_images(mcle, project):
    disks, snaps, images = mk(c.DisksClient, mcle), mk(c.SnapshotsClient, mcle), mk(c.ImagesClient, mcle)
    disks.insert(project=project, zone=Z, disk_resource=c.Disk(name="data", size_gb=20)).result()
    disks.create_snapshot(project=project, zone=Z, disk="data", snapshot_resource=c.Snapshot(name="one")).result()
    snaps.insert(project=project, snapshot_resource=c.Snapshot(
        name="two", source_disk=f"zones/{Z}/disks/data")).result()
    got = snaps.get(project=project, snapshot="one")
    assert got.status == "READY" and got.disk_size_gb == 20 and got.source_disk.endswith("/disks/data")
    assert names(snaps.list(project=project)) == ["one", "two"]
    snaps.set_labels(project=project, resource="one", global_set_labels_request_resource=c.GlobalSetLabelsRequest(
        labels={"a": "b"}, label_fingerprint=got.label_fingerprint)).result()
    assert dict(snaps.get(project=project, snapshot="one").labels) == {"a": "b"}
    snaps.delete(project=project, snapshot="two").result()
    with pytest.raises(ex.NotFound):
        snaps.get(project=project, snapshot="two")

    images.insert(project=project, image_resource=c.Image(
        name="base", family="app", source_disk=f"zones/{Z}/disks/data")).result()
    assert names(images.list(project=project)) == ["base"]
    assert images.get_from_family(project=project, family="app").name == "base"
    images.patch(project=project, image="base", image_resource=c.Image(description="d")).result()
    got = images.get(project=project, image="base")
    assert got.description == "d" and got.status == "READY"
    images.set_labels(project=project, resource="base", global_set_labels_request_resource=c.GlobalSetLabelsRequest(
        labels={"a": "b"}, label_fingerprint=got.label_fingerprint)).result()
    images.delete(project=project, image="base").result()
    assert names(images.list(project=project)) == []


def lifecycle(client, args, resource, key, patch=True):
    """insert, get, list, patch for one resource."""
    client.insert(**args, **{f"{key}_resource": resource}).result()
    assert client.get(**args, **{key: resource.name}).name == resource.name
    assert names(client.list(**args)) == [resource.name]
    if patch:
        client.patch(**args, **{key: resource.name}, **{f"{key}_resource": type(resource)(description="patched")}).result()
        assert client.get(**args, **{key: resource.name}).description == "patched"
    return client.get(**args, **{key: resource.name}).self_link


def test_load_balancer_chain(mcle, project):
    g, rg = {"project": project}, {"project": project, "region": R}
    checks = mk(c.HealthChecksClient, mcle)
    services = mk(c.BackendServicesClient, mcle)
    maps = mk(c.UrlMapsClient, mcle)
    http = mk(c.TargetHttpProxiesClient, mcle)
    https = mk(c.TargetHttpsProxiesClient, mcle)
    certs = mk(c.SslCertificatesClient, mcle)
    rules = mk(c.GlobalForwardingRulesClient, mcle)

    check = c.HealthCheck(name="hc", http_health_check=c.HTTPHealthCheck(port=80))
    lifecycle(checks, g, check, "health_check")
    assert checks.get(**g, health_check="hc").type_ == "HTTP"
    checks.update(**g, health_check="hc", health_check_resource=check).result()
    with pytest.raises(ex.BadRequest):
        services.insert(**g, backend_service_resource=c.BackendService(name="bad", health_checks=["nope"])).result()
    svc = lifecycle(services, g, c.BackendService(name="web", health_checks=[
        f"projects/{project}/global/healthChecks/hc"]), "backend_service")
    services.update(**g, backend_service="web", backend_service_resource=c.BackendService(timeout_sec=10)).result()
    assert services.get(**g, backend_service="web").timeout_sec == 10
    lifecycle(maps, g, c.UrlMap(name="map", default_service=svc), "url_map")
    maps.update(**g, url_map="map", url_map_resource=c.UrlMap(default_service=svc)).result()
    maps.invalidate_cache(**g, url_map="map",
                          cache_invalidation_rule_resource=c.CacheInvalidationRule(path="/*")).result()
    map_link = maps.get(**g, url_map="map").self_link

    cert = certs.insert(**g, ssl_certificate_resource=c.SslCertificate(
        name="cert", self_managed=c.SslCertificateSelfManagedSslCertificate(certificate="c", private_key="k")))
    cert.result()
    stored = certs.get(**g, ssl_certificate="cert")
    assert not stored.self_managed.private_key and names(certs.list(**g)) == ["cert"]

    lifecycle(http, g, c.TargetHttpProxy(name="hp", url_map=map_link), "target_http_proxy")
    http.set_url_map(**g, target_http_proxy="hp", url_map_reference_resource=c.UrlMapReference(url_map=map_link)).result()
    proxy = lifecycle(https, g, c.TargetHttpsProxy(name="sp", url_map=map_link, ssl_certificates=[stored.self_link]),
                      "target_https_proxy")
    https.set_url_map(**g, target_https_proxy="sp", url_map_reference_resource=c.UrlMapReference(url_map=map_link)).result()
    https.set_ssl_certificates(**g, target_https_proxy="sp", target_https_proxies_set_ssl_certificates_request_resource=
                               c.TargetHttpsProxiesSetSslCertificatesRequest(ssl_certificates=[stored.self_link])).result()

    lifecycle(rules, g, c.ForwardingRule(name="fr", target=proxy, port_range="443"), "forwarding_rule", patch=False)
    rules.set_target(**g, forwarding_rule="fr", target_reference_resource=c.TargetReference(target=proxy)).result()
    fr = rules.get(**g, forwarding_rule="fr")
    assert fr.I_p_address and fr.I_p_protocol == "TCP"
    rules.set_labels(**g, resource="fr", global_set_labels_request_resource=c.GlobalSetLabelsRequest(
        labels={"a": "b"}, label_fingerprint=fr.label_fingerprint)).result()
    rules.patch(**g, forwarding_rule="fr", forwarding_rule_resource=c.ForwardingRule(network_tier="PREMIUM")).result()

    for client, key, name in ((checks, "health_check", "hc"), (services, "backend_service", "web"),
                              (maps, "url_map", "map"), (https, "target_https_proxy", "sp"),
                              (certs, "ssl_certificate", "cert")):
        with pytest.raises(ex.BadRequest):
            client.delete(**g, **{key: name}).result()
    for client, key, name in ((rules, "forwarding_rule", "fr"), (https, "target_https_proxy", "sp"),
                              (http, "target_http_proxy", "hp"), (maps, "url_map", "map"),
                              (services, "backend_service", "web"), (checks, "health_check", "hc"),
                              (certs, "ssl_certificate", "cert")):
        client.delete(**g, **{key: name}).result()
        assert names(client.list(**g)) == []

    rchecks = mk(c.RegionHealthChecksClient, mcle)
    rservices = mk(c.RegionBackendServicesClient, mcle)
    rrules = mk(c.ForwardingRulesClient, mcle)
    link = lifecycle(rchecks, rg, c.HealthCheck(name="hc", tcp_health_check=c.TCPHealthCheck(port=1)), "health_check")
    rchecks.update(**rg, health_check="hc", health_check_resource=c.HealthCheck(timeout_sec=3)).result()
    lifecycle(rservices, rg, c.BackendService(name="web", health_checks=[link]), "backend_service")
    rservices.update(**rg, backend_service="web", backend_service_resource=c.BackendService(timeout_sec=9)).result()
    rrules.insert(**rg, forwarding_rule_resource=c.ForwardingRule(name="fr", I_p_address="10.0.0.9")).result()
    assert rrules.get(**rg, forwarding_rule="fr").I_p_address == "10.0.0.9" and names(rrules.list(**rg)) == ["fr"]
    rrules.set_labels(**rg, resource="fr", region_set_labels_request_resource=c.RegionSetLabelsRequest(labels={})).result()
    rrules.set_target(**rg, forwarding_rule="fr", target_reference_resource=c.TargetReference()).result()
    rrules.patch(**rg, forwarding_rule="fr", forwarding_rule_resource=c.ForwardingRule(network_tier="STANDARD")).result()
    for client, key, name in ((rrules, "forwarding_rule", "fr"), (rservices, "backend_service", "web"),
                              (rchecks, "health_check", "hc")):
        client.delete(**rg, **{key: name}).result()


def test_instance_groups_routes_and_autoscalers(mcle, project):
    zone = {"project": project, "zone": Z}
    instances, groups = mk(c.InstancesClient, mcle), mk(c.InstanceGroupsClient, mcle)
    instances.insert(**zone, instance_resource=c.Instance(name="vm", machine_type="e2-small")).result()
    groups.insert(**zone, instance_group_resource=c.InstanceGroup(name="g")).result()
    member = c.InstanceReference(instance=f"zones/{Z}/instances/vm")
    groups.add_instances(**zone, instance_group="g", instance_groups_add_instances_request_resource=
                         c.InstanceGroupsAddInstancesRequest(instances=[member])).result()
    groups.set_named_ports(**zone, instance_group="g", instance_groups_set_named_ports_request_resource=
                           c.InstanceGroupsSetNamedPortsRequest(named_ports=[c.NamedPort(name="http", port=80)])).result()
    got = groups.get(**zone, instance_group="g")
    assert got.size == 1 and got.named_ports[0].port == 80 and names(groups.list(**zone)) == ["g"]
    listed = groups.list_instances(**zone, instance_group="g",
                                   instance_groups_list_instances_request_resource=c.InstanceGroupsListInstancesRequest())
    assert [i.instance.rsplit("/", 1)[1] for i in listed] == ["vm"]
    groups.remove_instances(**zone, instance_group="g", instance_groups_remove_instances_request_resource=
                            c.InstanceGroupsRemoveInstancesRequest(instances=[member])).result()
    assert groups.get(**zone, instance_group="g").size == 0
    groups.delete(**zone, instance_group="g").result()

    templates, managers = mk(c.InstanceTemplatesClient, mcle), mk(c.InstanceGroupManagersClient, mcle)
    for name in ("a", "b"):
        templates.insert(project=project, instance_template_resource=c.InstanceTemplate(
            name=name, properties=c.InstanceProperties(machine_type="e2-small"))).result()
    managers.insert(**zone, instance_group_manager_resource=c.InstanceGroupManager(
        name="m", base_instance_name="m", target_size=1,
        instance_template=f"projects/{project}/global/instanceTemplates/a")).result()
    managers.resize(**zone, instance_group_manager="m", size=3).result()
    managers.set_instance_template(**zone, instance_group_manager="m",
                                   instance_group_managers_set_instance_template_request_resource=
                                   c.InstanceGroupManagersSetInstanceTemplateRequest(
                                       instance_template=f"projects/{project}/global/instanceTemplates/b")).result()
    got = managers.get(**zone, instance_group_manager="m")
    assert got.target_size == 3 and got.instance_template.endswith("/b")

    scalers = mk(c.AutoscalersClient, mcle)
    scalers.insert(**zone, autoscaler_resource=c.Autoscaler(name="s", target=got.self_link)).result()
    assert scalers.get(**zone, autoscaler="s").status == "ACTIVE" and names(scalers.list(**zone)) == ["s"]
    scalers.patch(request=c.PatchAutoscalerRequest(
        **zone, autoscaler="s", autoscaler_resource=c.Autoscaler(description="p"))).result()
    scalers.update(**zone, autoscaler_resource=c.Autoscaler(
        name="s", target=got.self_link, description="u")).result()
    assert scalers.get(**zone, autoscaler="s").description == "u"
    scalers.delete(**zone, autoscaler="s").result()

    routes = mk(c.RoutesClient, mcle)
    routes.insert(project=project, route_resource=c.Route(
        name="out", network="default", dest_range="0.0.0.0/0", next_hop_ip="10.0.0.1")).result()
    assert routes.get(project=project, route="out").priority == 1000 and names(routes.list(project=project)) == ["out"]
    routes.delete(project=project, route="out").result()
