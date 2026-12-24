# verifies(L2): oci/objectstorage: GetNamespace, CreateBucket, GetBucket, ListBuckets, UpdateBucket, DeleteBucket
"""Buckets through the Object Storage SDK."""
import uuid

import oci

from test_oci_objects import COMP, M, client, error  # noqa: F401  (fixture)


def test_buckets(client):  # noqa: F811
    ns = client.get_namespace().data
    run = uuid.uuid4().hex[:8]
    comp = f"ocid1.compartment.oc1..{run}"
    names = [f"b-{run}-{i}" for i in range(3)]
    for name in names:
        client.create_bucket(ns, M.CreateBucketDetails(name=name, compartment_id=comp, freeform_tags={"a": "1"}))
    assert error(client.create_bucket, ns, M.CreateBucketDetails(name=names[0], compartment_id=comp)) == (
        409, "BucketAlreadyExists")
    assert error(client.create_bucket, ns, M.CreateBucketDetails(name="no spaces", compartment_id=comp)) == (
        400, "InvalidBucketName")
    for option in ({"public_access_type": "ObjectRead"}, {"storage_tier": "Archive"},
                   {"auto_tiering": "InfrequentAccess"}):
        assert error(client.create_bucket, ns,
                     M.CreateBucketDetails(name=f"x-{run}", compartment_id=comp, **option))[0] == 400

    first = client.list_buckets(ns, comp, limit=2)
    rest = client.list_buckets(ns, comp, limit=2, page=first.next_page)
    assert first.has_next_page and not rest.has_next_page
    assert sorted(b.name for b in first.data + rest.data) == names
    assert client.list_buckets(ns, COMP + run).data == []

    client.put_object(ns, names[0], "o", b"12345")
    got = client.get_bucket(ns, names[0], fields=["approximateCount", "approximateSize"])
    assert (got.data.approximate_count, got.data.approximate_size) == (1, 5)
    assert got.data.versioning == "Disabled" and got.data.freeform_tags == {"a": "1"}
    etag = got.headers["etag"]
    assert error(client.get_bucket, ns, names[0], if_match="stale") == (412, "NoEtagMatch")

    change = M.UpdateBucketDetails(versioning="Enabled", freeform_tags={"b": "2"})
    assert error(client.update_bucket, ns, names[0], change, if_match="stale") == (412, "NoEtagMatch")
    updated = client.update_bucket(ns, names[0], change, if_match=etag).data
    assert updated.versioning == "Enabled" and updated.freeform_tags == {"b": "2"}
    assert error(client.update_bucket, ns, names[0], M.UpdateBucketDetails(name="other"))[0] == 400
    client.put_object(ns, names[0], "o", b"new")
    assert len(client.list_object_versions(ns, names[0]).data.items) == 2

    assert error(client.delete_bucket, ns, names[0]) == (409, "BucketNotEmpty")
    assert error(client.delete_bucket, ns, names[1], if_match="stale") == (412, "NoEtagMatch")
    client.delete_bucket(ns, names[1])
    assert error(client.get_bucket, ns, names[1]) == (404, "BucketNotFound")
    assert sorted(b.name for b in oci.pagination.list_call_get_all_results(client.list_buckets, ns, comp).data) == [
        names[0], names[2]]
