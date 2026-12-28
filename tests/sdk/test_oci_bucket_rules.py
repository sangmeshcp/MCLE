# verifies(L2): oci/objectstorage: HeadBucket, CreateRetentionRule, GetRetentionRule, UpdateRetentionRule, ListRetentionRules, DeleteRetentionRule
# verifies(L2): oci/objectstorage: CreateReplicationPolicy, GetReplicationPolicy, ListReplicationPolicies, DeleteReplicationPolicy, ListReplicationSources, MakeBucketWritable
# verifies(L2): oci/objectstorage: CopyObject, GetWorkRequest, ListWorkRequests, ListWorkRequestErrors, ListWorkRequestLogs
import datetime

import oci
import pytest

from test_oci_iam import TENANCY
from test_oci_iam_compartments import Tenant, enforce

M = oci.object_storage.models
COMP = "ocid1.compartment.oc1..c"


@pytest.fixture
def os_client(mcle, tmp_path):
    t = Tenant(mcle, tmp_path)
    return oci.object_storage.ObjectStorageClient(t.cfg, signer=t.admin, service_endpoint=mcle), t


def bucket(client, ns, name, **kw):
    client.create_bucket(ns, M.CreateBucketDetails(name=name, compartment_id=COMP, **kw))


def error(fn, *a, **kw):
    with pytest.raises(oci.exceptions.ServiceError) as e:
        fn(*a, **kw)
    return e.value.status, e.value.code


def test_retention_rules(os_client):
    c, _ = os_client
    ns = c.get_namespace().data
    bucket(c, ns, "kept")
    assert c.head_bucket(ns, "kept").headers["etag"]
    assert error(c.head_bucket, ns, "nothing")[0] == 404
    c.put_object(ns, "kept", "a", b"1")

    rule = c.create_retention_rule(ns, "kept", M.CreateRetentionRuleDetails(
        display_name="year", duration=M.Duration(time_amount=1, time_unit="YEARS"))).data
    assert c.get_retention_rule(ns, "kept", rule.id).data.duration.time_amount == 1
    assert [r.id for r in c.list_retention_rules(ns, "kept").data.items] == [rule.id]
    c.put_object(ns, "kept", "new", b"first write is allowed")
    for call in [(c.delete_object, ns, "kept", "a"), (c.put_object, ns, "kept", "a", b"2"),
                 (c.rename_object, ns, "kept", M.RenameObjectDetails(source_name="a", new_name="b"))]:
        assert error(*call) == (403, "RetentionRuleViolation")
    assert error(c.update_bucket, ns, "kept", M.UpdateBucketDetails(versioning="Enabled"))[0] == 409

    soon = datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(days=1)
    assert error(c.update_retention_rule, ns, "kept", rule.id,
                 M.UpdateRetentionRuleDetails(time_rule_locked=soon))[0] == 400
    changed = c.update_retention_rule(ns, "kept", rule.id, M.UpdateRetentionRuleDetails(
        display_name="days", duration=M.Duration(time_amount=10, time_unit="DAYS"))).data
    assert (changed.display_name, changed.duration.time_unit) == ("days", "DAYS")
    c.delete_retention_rule(ns, "kept", rule.id)
    assert error(c.get_retention_rule, ns, "kept", rule.id)[0] == 404
    c.delete_object(ns, "kept", "a")


def test_copy_and_replication(os_client):
    c, _ = os_client
    ns = c.get_namespace().data
    for name in ["src", "dst", "other"]:
        bucket(c, ns, name)
    c.put_object(ns, "src", "before", b"old")
    etag = c.put_object(ns, "src", "doc", b"body", opc_meta={"k": "v"}).headers["etag"]

    def copy(**kw):
        d = dict(source_object_name="doc", destination_region="us-ashburn-1", destination_namespace=ns,
                 destination_bucket="other", destination_object_name="copy")
        return c.copy_object(ns, "src", M.CopyObjectDetails(**{**d, **kw}))

    assert error(copy, source_object_if_match_e_tag="nope") == (412, "IfMatchFailed")
    wr = copy(source_object_if_match_e_tag=etag).headers["opc-work-request-id"]
    got = c.get_work_request(wr).data
    assert (got.operation_type, got.status) == ("COPY_OBJECT", "COMPLETED")
    assert [w.id for w in c.list_work_requests(COMP).data] == [wr]
    assert c.list_work_request_errors(wr).data == [] and c.list_work_request_logs(wr).data == []
    assert c.get_object(ns, "other", "copy").data.content == b"body"
    assert c.head_object(ns, "other", "copy").headers["opc-meta-k"] == "v"

    policy = c.create_replication_policy(ns, "src", M.CreateReplicationPolicyDetails(
        name="mirror", destination_region_name="us-phoenix-1", destination_bucket_name="dst")).data
    assert c.get_replication_policy(ns, "src", policy.id).data.status == "ACTIVE"
    assert [p.id for p in c.list_replication_policies(ns, "src").data] == [policy.id]
    assert [s.source_bucket_name for s in c.list_replication_sources(ns, "dst").data] == ["src"]
    assert c.get_bucket(ns, "src").data.replication_enabled and c.get_bucket(ns, "dst").data.is_read_only
    assert error(c.put_object, ns, "dst", "x", b"1") == (403, "NotAllowed")
    assert error(c.delete_bucket, ns, "dst")[0] == 409

    c.put_object(ns, "src", "after", b"new")
    c.rename_object(ns, "src", M.RenameObjectDetails(source_name="after", new_name="renamed"))
    assert [o.name for o in c.list_objects(ns, "dst").data.objects] == ["renamed"]
    c.delete_object(ns, "src", "renamed")
    assert c.list_objects(ns, "dst").data.objects == []

    c.make_bucket_writable(ns, "dst")
    c.put_object(ns, "dst", "mine", b"1")
    assert c.get_replication_policy(ns, "src", policy.id).data.status == "CLIENT_ERROR"
    c.delete_replication_policy(ns, "src", policy.id)
    assert c.list_replication_policies(ns, "src").data == []


def test_iam_on_copy_and_rules(os_client, mcle):
    c, t = os_client
    ns = c.get_namespace().data
    bucket(c, ns, "from")
    bucket(c, ns, "to")
    c.put_object(ns, "from", "doc", b"body")
    reader = t.principal("os-reader", "Allow group {group} to read object-family in tenancy")
    writer = t.principal("os-writer", "Allow group {group} to manage object-family in tenancy")
    details = M.CopyObjectDetails(source_object_name="doc", destination_region="us-ashburn-1",
                                  destination_namespace=ns, destination_bucket="to", destination_object_name="doc")
    rule = M.CreateRetentionRuleDetails(duration=M.Duration(time_amount=1, time_unit="DAYS"))
    as_user = lambda who: oci.object_storage.ObjectStorageClient(who[0], signer=who[1], service_endpoint=mcle)
    enforce(mcle)
    try:
        assert error(as_user(reader).copy_object, ns, "from", details)[0] == 404
        assert error(as_user(reader).create_retention_rule, ns, "to", rule)[0] == 404
        assert as_user(writer).copy_object(ns, "from", details).status == 202
        assert as_user(writer).create_retention_rule(ns, "to", rule).status == 200
    finally:
        enforce(mcle, "audit")
