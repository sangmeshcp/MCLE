# verifies(L2): gcp/storage: buckets.insert, buckets.get, buckets.patch, buckets.update, buckets.delete, buckets.list
# verifies(L2): gcp/storage: buckets.getIamPolicy, buckets.setIamPolicy
import pytest
from google.api_core import exceptions as ex
from google.auth.credentials import AnonymousCredentials
from google.cloud import storage


@pytest.fixture
def client(mcle):
    return storage.Client(project="p1", credentials=AnonymousCredentials(),
                          client_options={"api_endpoint": mcle})


def test_bucket_lifecycle_and_config(client):
    bucket = client.create_bucket("gcs-cfg-a", location="us-central1")
    assert bucket.location == "US-CENTRAL1" and bucket.location_type == "region"
    assert bucket.storage_class == "STANDARD" and bucket.metageneration == 1

    with pytest.raises(ex.Conflict):
        client.create_bucket("gcs-cfg-a")
    for bad in ("ab", "Upper-Case", "x" * 64, "has space"):
        with pytest.raises(ex.BadRequest):
            client.create_bucket(bad)

    got = client.get_bucket("gcs-cfg-a")
    assert got.name == "gcs-cfg-a" and got.id == "gcs-cfg-a" and got.etag == bucket.etag
    with pytest.raises(ex.NotFound):
        client.get_bucket("gcs-cfg-missing")
    with pytest.raises(ex.PreconditionFailed):
        client.bucket("gcs-cfg-a").reload(if_metageneration_match=99)
    with pytest.raises(ex.NotModified):
        client.bucket("gcs-cfg-a").reload(if_metageneration_not_match=1)
    pending = client.get_bucket("gcs-cfg-a")
    pending.labels = {"pending": "x"}
    with pytest.raises(ex.NotModified):
        pending.patch(if_metageneration_not_match=pending.metageneration)
    with pytest.raises(ex.NotModified):
        pending.update(if_metageneration_not_match=pending.metageneration)

    got.labels = {"env": "dev", "team": "a"}
    got.versioning_enabled = True
    got.add_lifecycle_delete_rule(age=30)
    got.patch()
    assert got.metageneration == 2 and got.etag != bucket.etag
    fresh = client.get_bucket("gcs-cfg-a")
    assert fresh.labels == {"env": "dev", "team": "a"} and fresh.versioning_enabled
    assert [r["condition"]["age"] for r in fresh.lifecycle_rules] == [30]

    fresh.labels = {"env": "prod"}
    fresh.patch()
    assert client.get_bucket("gcs-cfg-a").labels == {"env": "prod"}
    assert client.get_bucket("gcs-cfg-a").versioning_enabled

    with pytest.raises(ex.PreconditionFailed):
        stale = client.get_bucket("gcs-cfg-a")
        stale.labels = {"x": "y"}
        stale.patch(if_metageneration_match=1)

    # PUT replaces optional configuration omitted from the body.
    replace = client.bucket("gcs-cfg-a")
    replace.labels = {"only": "this"}
    replace.update()
    after = client.get_bucket("gcs-cfg-a")
    assert after.labels == {"only": "this"} and not after.versioning_enabled and not list(after.lifecycle_rules)

    missing = client.bucket("gcs-cfg-missing")
    with pytest.raises(ex.NotFound):
        missing.patch()
    with pytest.raises(ex.NotFound):
        missing.delete()


def test_bucket_list_paging_and_delete(client):
    for n in ("gcs-list-c", "gcs-list-a", "gcs-list-b", "gcs-other"):
        client.create_bucket(n)
    names = [b.name for b in client.list_buckets(prefix="gcs-list-")]
    assert names == ["gcs-list-a", "gcs-list-b", "gcs-list-c"]

    pages = client.list_buckets(prefix="gcs-list-", page_size=2).pages
    assert [[b.name for b in p] for p in pages] == [["gcs-list-a", "gcs-list-b"], ["gcs-list-c"]]
    assert [b.name for b in client.list_buckets(max_results=1, prefix="gcs-list-")] == ["gcs-list-a"]
    assert list(client.list_buckets(prefix="gcs-nothing-")) == []

    first = client.list_buckets(prefix="gcs-list-", page_size=1)
    page = next(iter(first.pages))
    assert [b.name for b in page] == ["gcs-list-a"]
    client.bucket("gcs-list-a").delete()
    rest = [b.name for p in client.list_buckets(prefix="gcs-list-", page_size=1, page_token=first.next_page_token).pages for b in p]
    assert rest == ["gcs-list-b", "gcs-list-c"]
    client.create_bucket("gcs-list-a")

    long_name = "a" * 60 + ".example.com"
    assert client.create_bucket(long_name).name == long_name
    client.bucket(long_name).delete()

    full = client.bucket("gcs-list-a")
    full.blob("keep").upload_from_string(b"x")
    with pytest.raises(ex.Conflict):
        full.delete()
    full.blob("keep").delete()
    full.delete()
    with pytest.raises(ex.NotFound):
        client.get_bucket("gcs-list-a")
    client.bucket("gcs-list-b").delete()
    assert [b.name for b in client.list_buckets(prefix="gcs-list-")] == ["gcs-list-c"]


def test_bucket_iam_policy(client):
    bucket = client.create_bucket("gcs-iam-a")
    empty = bucket.get_iam_policy(requested_policy_version=3)
    assert not list(empty.bindings) and empty.etag

    empty.bindings = [{"role": "roles/storage.objectViewer", "members": {"user:dev@example.com"}}]
    saved = bucket.set_iam_policy(empty)
    assert saved.etag != empty.etag
    assert [(b["role"], set(b["members"])) for b in saved.bindings] == [
        ("roles/storage.objectViewer", {"user:dev@example.com"})]
    assert bucket.get_iam_policy(requested_policy_version=3).etag == saved.etag

    empty.bindings = []
    with pytest.raises(ex.PreconditionFailed):
        bucket.set_iam_policy(empty)

    gone = client.bucket("gcs-iam-missing")
    with pytest.raises(ex.NotFound):
        gone.get_iam_policy()
    with pytest.raises(ex.NotFound):
        gone.set_iam_policy(saved)
