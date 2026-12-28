# verifies(L2): oci/monitoring: CreateAlarmSuppression, GetAlarmSuppression, ListAlarmSuppressions, DeleteAlarmSuppression, RemoveAlarmSuppression, ChangeAlarmCompartment
# verifies(L2): oci/logging: ChangeLogGroupCompartment, ChangeLogLogGroup, CreateLogSavedSearch, GetLogSavedSearch, ListLogSavedSearches, UpdateLogSavedSearch, DeleteLogSavedSearch
# verifies(L2): oci/events: ChangeRuleCompartment
# verifies(L2): oci/apigateway: CreateApi, GetApi, ListApis, UpdateApi, DeleteApi, GetApiContent, ChangeApiCompartment
# verifies(L2): oci/apigateway: CreateCertificate, GetCertificate, ListCertificates, UpdateCertificate, DeleteCertificate, ChangeCertificateCompartment
# verifies(L2): oci/apigateway: ChangeGatewayCompartment, ChangeDeploymentCompartment
# verifies(L2): oci/containerinstances: ListContainerInstanceShapes
import datetime

import oci
import pytest

from test_oci_iam_compartments import Tenant, enforce

COMP = "ocid1.compartment.oc1..c"
OTHER = "ocid1.compartment.oc1..d"


def status(fn, *a, **kw):
    with pytest.raises(oci.exceptions.ServiceError) as e:
        fn(*a, **kw)
    return e.value.status


def test_alarm_suppressions_and_logging(mcle, tmp_path):
    t = Tenant(mcle, tmp_path)
    kw = {"signer": t.admin, "service_endpoint": mcle}
    mon = oci.monitoring.MonitoringClient(t.cfg, **kw)
    M = oci.monitoring.models
    alarm = mon.create_alarm(M.CreateAlarmDetails(
        compartment_id=COMP, display_name="a", metric_compartment_id=COMP, namespace="ns",
        query="m[1m].mean() > 1", severity="CRITICAL", destinations=["ocid1.onstopic.oc1..t"], is_enabled=True)).data
    start = datetime.datetime(2020, 1, 1, tzinfo=datetime.timezone.utc)
    end = datetime.datetime(2099, 1, 1, tzinfo=datetime.timezone.utc)
    mon.update_alarm(alarm.id, M.UpdateAlarmDetails(suppression=M.Suppression(time_suppress_from=start, time_suppress_until=end)))
    mon.remove_alarm_suppression(alarm.id)
    assert mon.get_alarm(alarm.id).data.suppression is None

    if hasattr(mon, "create_alarm_suppression"):
        sup = mon.create_alarm_suppression(M.CreateAlarmSuppressionDetails(
            display_name="s", alarm_suppression_target=M.AlarmSuppressionAlarmTarget(alarm_id=alarm.id),
            time_suppress_from=start, time_suppress_until=end)).data
        assert sup.compartment_id == COMP
        assert mon.get_alarm_suppression(sup.id).data.alarm_suppression_target.alarm_id == alarm.id
        assert [s.id for s in mon.list_alarm_suppressions(alarm_id=alarm.id).data.items] == [sup.id]
        mon.delete_alarm_suppression(sup.id)
        assert mon.list_alarm_suppressions(alarm_id=alarm.id).data.items == []

    log = oci.logging.LoggingManagementClient(t.cfg, **kw)
    L = oci.logging.models

    def group(name):
        log.create_log_group(L.CreateLogGroupDetails(compartment_id=COMP, display_name=name))
        return [g for g in log.list_log_groups(COMP).data if g.display_name == name][0].id

    first, second = group("g1"), group("g2")
    log.create_log(first, L.CreateLogDetails(display_name="l", log_type="CUSTOM"))
    lid = log.list_logs(first).data[0].id
    log.change_log_log_group(first, lid, L.ChangeLogLogGroupDetails(target_log_group_id=second))
    assert [x.id for x in log.list_logs(second).data] == [lid]
    log.change_log_group_compartment(second, L.ChangeLogGroupCompartmentDetails(compartment_id=OTHER))
    assert log.get_log_group(second).data.compartment_id == OTHER

    saved = log.create_log_saved_search(L.CreateLogSavedSearchDetails(compartment_id=COMP, name="q", query="search")).data
    log.update_log_saved_search(saved.id, L.UpdateLogSavedSearchDetails(description="d"))
    assert log.get_log_saved_search(saved.id).data.description == "d"
    assert [s.name for s in log.list_log_saved_searches(COMP).data.items] == ["q"]

    viewer = oci.monitoring.MonitoringClient(
        t.cfg, signer=t.principal("alview", "Allow group {group} to read alarms in tenancy")[1], service_endpoint=mcle)
    enforce(mcle)
    try:
        assert viewer.get_alarm(alarm.id).data.id == alarm.id
        assert status(viewer.change_alarm_compartment, alarm.id,
                      M.ChangeAlarmCompartmentDetails(compartment_id=OTHER)) == 404
    finally:
        enforce(mcle, "audit")
    mon.change_alarm_compartment(alarm.id, M.ChangeAlarmCompartmentDetails(compartment_id=OTHER))
    assert mon.get_alarm(alarm.id).data.compartment_id == OTHER
    log.delete_log_saved_search(saved.id)
    assert status(log.get_log_saved_search, saved.id) == 404


def test_events_and_apis(mcle, tmp_path):
    t = Tenant(mcle, tmp_path)
    kw = {"signer": t.admin, "service_endpoint": mcle}
    ev = oci.events.EventsClient(t.cfg, **kw)
    E = oci.events.models
    rule = ev.create_rule(E.CreateRuleDetails(
        compartment_id=COMP, display_name="r", is_enabled=True, condition="{}",
        actions=E.ActionDetailsList(actions=[E.CreateNotificationServiceActionDetails(
            topic_id="ocid1.onstopic.oc1..t", is_enabled=True)]))).data
    ev.change_rule_compartment(rule.id, E.ChangeRuleCompartmentDetails(compartment_id=OTHER))
    assert ev.get_rule(rule.id).data.compartment_id == OTHER

    ag = oci.apigateway.ApiGatewayClient(t.cfg, **kw)
    A = oci.apigateway.models
    api = ag.create_api(A.CreateApiDetails(compartment_id=COMP, display_name="api", content="openapi: 3.0.0")).data
    assert ag.get_api_content(api.id).data.content == b"openapi: 3.0.0"
    ag.update_api(api.id, A.UpdateApiDetails(display_name="api2"))
    assert ag.get_api(api.id).data.display_name == "api2"
    assert [a.id for a in ag.list_apis(COMP).data.items] == [api.id]
    ag.change_api_compartment(api.id, A.ChangeApiCompartmentDetails(compartment_id=OTHER))
    ag.delete_api(api.id)
    assert status(ag.get_api, api.id) == 404

    cert = ag.create_certificate(A.CreateCertificateDetails(
        compartment_id=COMP, display_name="c", private_key="KEY", certificate="CERT")).data
    assert "KEY" not in str(ag.get_certificate(cert.id).data)
    ag.update_certificate(cert.id, A.UpdateCertificateDetails(display_name="c2"))
    assert [c.display_name for c in ag.list_certificates(COMP).data.items] == ["c2"]
    ag.change_certificate_compartment(cert.id, A.ChangeCertificateCompartmentDetails(compartment_id=OTHER))
    ag.delete_certificate(cert.id)
    assert status(ag.get_certificate, cert.id) == 404

    ci = oci.container_instances.ContainerInstanceClient(t.cfg, **kw)
    assert ci.list_container_instance_shapes(COMP).data.items[0].name.startswith("CI.")


def test_gateway_and_deployment_moves(mcle, tmp_path):
    t = Tenant(mcle, tmp_path)
    kw = {"signer": t.admin, "service_endpoint": mcle}
    net = oci.core.VirtualNetworkClient(t.cfg, **kw)
    V, A = oci.core.models, oci.apigateway.models
    vcn = net.create_vcn(V.CreateVcnDetails(compartment_id=COMP, cidr_block="10.0.0.0/16")).data
    subnet = net.create_subnet(V.CreateSubnetDetails(compartment_id=COMP, vcn_id=vcn.id, cidr_block="10.0.1.0/24")).data
    gws = oci.apigateway.GatewayClient(t.cfg, **kw)
    deps = oci.apigateway.DeploymentClient(t.cfg, **kw)
    gateway = gws.create_gateway(A.CreateGatewayDetails(compartment_id=COMP, endpoint_type="PUBLIC", subnet_id=subnet.id)).data
    dep = deps.create_deployment(A.CreateDeploymentDetails(
        compartment_id=COMP, gateway_id=gateway.id, path_prefix="/v1", specification=A.ApiSpecification())).data
    gws.change_gateway_compartment(gateway.id, A.ChangeGatewayCompartmentDetails(compartment_id=OTHER))
    deps.change_deployment_compartment(dep.id, A.ChangeDeploymentCompartmentDetails(compartment_id=OTHER))
    assert gws.get_gateway(gateway.id).data.compartment_id == OTHER
    assert deps.get_deployment(dep.id).data.compartment_id == OTHER
