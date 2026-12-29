# verifies(L2): ibm/codeengine: create_build, list_builds, get_build, update_build, delete_build
# verifies(L2): ibm/codeengine: create_build_run, list_build_runs, get_build_run, delete_build_run
# verifies(L2): ibm/codeengine: create_binding, list_bindings, get_binding, delete_binding
# verifies(L2): ibm/codeengine: create_domain_mapping, list_domain_mappings, get_domain_mapping, update_domain_mapping, delete_domain_mapping
# verifies(L2): ibm/codeengine: create_persistent_data_store, list_persistent_data_stores, get_persistent_data_store, delete_persistent_data_store
# verifies(L2): ibm/codeengine: create_allowed_outbound_destination, list_allowed_outbound_destinations, get_allowed_outbound_destination
# verifies(L2): ibm/codeengine: update_allowed_outbound_destination, delete_allowed_outbound_destination
from ibm_code_engine_sdk.code_engine_v2 import CodeEngineV2
from ibm_platform_services import ResourceControllerV2

from test_ibm_users_roles import client, enforcing, status, world  # noqa: F401  (fixture)

CE = "api.us-south.codeengine.cloud.ibm.com"


def code_engine(world, headers):  # noqa: F811
    c = client(CodeEngineV2, world, CE, headers)
    c.set_service_url(f"{world.url}/v2")
    return c


def test_builds_report_that_nothing_is_built(world):  # noqa: F811
    ce = code_engine(world, world.admin)
    p = ce.create_project(name="builds").get_result()["id"]
    ce.create_secret(p, name="reg", format="registry",
                     data={"username": "u", "password": "p", "server": "icr.io"})
    build = ce.create_build(p, name="web", output_image="icr.io/ns/web", output_secret="reg",
                            strategy_type="dockerfile", source_url="https://example.com/repo").get_result()
    assert build["status"] == "ready" and build["strategy_size"] == "medium"
    assert status(ce.create_build, p, name="x", output_image="i", output_secret="nope",
                  strategy_type="dockerfile", source_url="https://example.com/r") == 400
    assert ce.update_build(p, "web", if_match=build["entity_tag"],
                           build={"strategy_size": "large"}).get_result()["strategy_size"] == "large"
    run = ce.create_build_run(p, build_name="web").get_result()
    assert run["status"] == "failed" and run["output_image"] == "icr.io/ns/web"
    assert "does not build container images" in ce.get_build_run(p, run["name"]).get_result()[
        "status_details"]["output_message"]
    assert [r["name"] for r in ce.list_build_runs(p, build_name="web").get_result()["build_runs"]] == [run["name"]]
    other = code_engine(world, world.user)
    with enforcing(world.url):
        assert status(other.delete_build, p, "web") == 403
    ce.delete_build_run(p, run["name"])
    assert [b["name"] for b in ce.list_builds(p).get_result()["builds"]] == ["web"]
    ce.delete_build(p, "web")
    assert status(ce.get_build, p, "web") == 404


def test_bindings_mappings_stores_and_destinations(world):  # noqa: F811
    rc = client(ResourceControllerV2, world, "resource-controller.cloud.ibm.com", world.admin)
    instance = rc.create_resource_instance(name="store", target="us-south", resource_group="default",
                                           resource_plan_id="cloud-object-storage-standard").get_result()
    key = rc.create_resource_key(name="ce", source=instance["id"]).get_result()
    ce = code_engine(world, world.admin)
    p = ce.create_project(name="extras").get_result()["id"]
    ce.create_job(p, name="job", image_reference="icr.io/codeengine/helloworld")
    secret = ce.create_secret(p, name="cos", format="service_access",
                              service_access={"resource_key": {"id": key["id"]}}).get_result()
    assert not secret.get("data") and secret["service_access"]["resource_key"]["id"] == key["id"]
    component = {"name": "job", "resource_type": "job_v2"}
    binding = ce.create_binding(p, component, "COS", "cos").get_result()
    assert binding["status"] == "ready"
    assert ce.get_binding(p, binding["id"]).get_result()["prefix"] == "COS"
    assert [b["id"] for b in ce.list_bindings(p).get_result()["bindings"]] == [binding["id"]]
    assert status(ce.create_binding, p, {"name": "no", "resource_type": "job_v2"}, "COS", "cos") == 400

    ce.create_secret(p, name="cert", format="tls", data={"tls_cert": "c", "tls_key": "k"})
    mapping = ce.create_domain_mapping(p, component, "www.example.com", "cert").get_result()
    assert mapping["cname_target"].endswith(".codeengine.appdomain.cloud")
    ce.update_domain_mapping(p, "www.example.com", if_match=mapping["entity_tag"], domain_mapping={"tls_secret": "cert"})
    assert len(ce.list_domain_mappings(p).get_result()["domain_mappings"]) == 1
    assert ce.get_domain_mapping(p, "www.example.com").get_result()["status"] == "ready"

    ce.create_persistent_data_store(p, "data", "object_storage", data={
        "bucket_name": "b", "bucket_location": "us-south", "secret_name": "cos"})
    assert ce.get_persistent_data_store(p, "data").get_result()["data"]["bucket_name"] == "b"
    # Older SDKs name the list method in the singular.
    stores = getattr(ce, "list_persistent_data_stores", None) or ce.list_persistent_data_store
    assert len(stores(p).get_result()["persistent_data_stores"]) == 1

    out = ce.create_allowed_outbound_destination(
        p, {"type": "cidr_block", "name": "office", "cidr_block": "192.0.2.0/24"}).get_result()
    ce.update_allowed_outbound_destination(p, "office", if_match=out["entity_tag"], allowed_outbound_destination={
        "type": "cidr_block", "cidr_block": "198.51.100.0/24"})
    assert ce.get_allowed_outbound_destination(p, "office").get_result()["cidr_block"] == "198.51.100.0/24"
    outbound = (getattr(ce, "list_allowed_outbound_destinations", None)
                or ce.list_allowed_outbound_destination)
    assert len(outbound(p).get_result()["allowed_outbound_destinations"]) == 1
    assert status(ce.create_allowed_outbound_destination, p,
                  {"type": "cidr_block", "name": "bad", "cidr_block": "nope"}) == 400

    other = code_engine(world, world.user)
    with enforcing(world.url):
        assert status(other.delete_binding, p, binding["id"]) == 403
    ce.delete_binding(p, binding["id"])
    ce.delete_domain_mapping(p, "www.example.com")
    ce.delete_persistent_data_store(p, "data")
    ce.delete_allowed_outbound_destination(p, "office")
    assert status(ce.get_binding, p, binding["id"]) == 404
    ce.delete_project(p)
