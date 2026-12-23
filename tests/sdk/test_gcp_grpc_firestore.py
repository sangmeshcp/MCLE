# The default Firestore client, which FIRESTORE_EMULATOR_HOST switches to plaintext gRPC (RFC 0008).
# verifies(L2): gcp/firestore: projects.databases.documents.listen, projects.databases.documents.write
# verifies(L2): gcp/firestore: projects.databases.documents.commit, projects.databases.documents.batchGet, projects.databases.documents.batchWrite, projects.databases.documents.runQuery, projects.databases.documents.runAggregationQuery
# verifies(L2): gcp/firestore: projects.databases.documents.listDocuments, projects.databases.documents.listCollectionIds, projects.databases.documents.beginTransaction, projects.databases.documents.rollback
import queue
import uuid

import pytest
import requests
from google.api_core import exceptions as ex
from google.cloud import firestore
from google.cloud.firestore_v1.base_query import FieldFilter

from conftest import start


@pytest.fixture
def project():
    return f"fs-{uuid.uuid4().hex[:8]}"


@pytest.fixture
def db(mcle, project, monkeypatch):
    monkeypatch.setenv("FIRESTORE_EMULATOR_HOST", mcle.split("://")[1])
    client = firestore.Client(project=project)
    yield client
    client.close()


def rest(url, project, path=""):
    return f"{url}/v1/projects/{project}/databases/(default)/documents{path}"


def test_documents_queries_and_transactions(db, mcle, project):
    ref = db.collection("users").document("ada")
    ref.create({"name": "Ada", "age": 36, "tags": ["a"], "at": firestore.SERVER_TIMESTAMP, "none": None})
    with pytest.raises(ex.AlreadyExists):
        ref.create({})
    snap = ref.get()
    assert snap.to_dict()["name"] == "Ada" and snap.to_dict()["at"].year and snap.update_time
    assert requests.get(rest(mcle, project, "/users/ada")).json()["fields"]["age"] == {"integerValue": "36"}
    requests.patch(rest(mcle, project, "/users/bob"), json={"fields": {"age": {"integerValue": "20"}}})

    ref.update({"age": firestore.Increment(1), "tags": firestore.ArrayUnion(["b"])},
               option=db.write_option(last_update_time=snap.update_time))
    with pytest.raises(ex.FailedPrecondition):
        ref.update({"age": 0}, option=db.write_option(last_update_time=snap.update_time))
    assert ref.get().to_dict()["age"] == 37

    users = db.collection("users")
    adults = users.where(filter=FieldFilter("age", ">", 25)).order_by("age").limit(5)
    assert [d.id for d in adults.stream()] == ["ada"]
    assert [d.id for d in users.order_by("age", direction="DESCENDING").stream()] == ["ada", "bob"]
    assert users.count().get()[0][0].value == 2
    assert [r.id for r in users.list_documents()] == ["ada", "bob"]
    assert [c.id for c in db.collections()] == ["users"]
    assert [s.exists for s in sorted(db.get_all([ref, users.document("zed")]), key=lambda s: s.id)] == [True, False]

    @firestore.transactional
    def birthday(transaction):
        age = ref.get(transaction=transaction).get("age")
        transaction.update(ref, {"age": age + 1})

    birthday(db.transaction())
    assert ref.get().get("age") == 38

    writer = db.bulk_writer()
    for i in range(30):
        writer.set(db.collection("bulk").document(str(i)), {"i": i})
    writer.close()
    assert db.collection("bulk").count().get()[0][0].value == 30
    ref.delete()
    assert not ref.get().exists


class Snapshots:
    def __init__(self):
        self.events = queue.Queue()

    def __call__(self, docs, changes, read_time):
        self.events.put(([d.id for d in docs], [(c.type.name, c.document.id) for c in changes]))

    def next(self):
        return self.events.get(timeout=15)

    def quiet(self):
        with pytest.raises(queue.Empty):
            self.events.get(timeout=0.5)


def test_on_snapshot_query_sees_add_change_delete(db, mcle, project):
    seen = Snapshots()
    watch = db.collection("live").where(filter=FieldFilter("n", ">", 0)).on_snapshot(seen)
    try:
        assert seen.next() == ([], [])
        a = db.collection("live").document("a")
        a.set({"n": 1})
        assert seen.next() == (["a"], [("ADDED", "a")])
        requests.patch(rest(mcle, project, "/live/a"), json={"fields": {"n": {"integerValue": "2"}}})
        assert seen.next() == (["a"], [("MODIFIED", "a")])
        a.set({"n": -1})  # leaves the query
        assert seen.next() == ([], [("REMOVED", "a")])
        a.set({"n": 3})
        assert seen.next() == (["a"], [("ADDED", "a")])
        a.delete()
        assert seen.next() == ([], [("REMOVED", "a")])
        seen.quiet()
    finally:
        watch.unsubscribe()


def test_on_snapshot_document(db):
    seen = Snapshots()
    ref = db.collection("one").document("d")
    ref.set({"v": 1})
    watch = ref.on_snapshot(seen)
    try:
        assert seen.next()[0] == ["d"]
        ref.update({"v": 2})
        assert seen.next() == (["d"], [("MODIFIED", "d")])
    finally:
        watch.unsubscribe()


def test_write_stream(db, mcle, project):
    database = f"projects/{project}/databases/(default)"
    name = f"{database}/documents/w/1"
    requests_ = [{"database": database}, {"writes": [{"update": {"name": name, "fields": {}}}]}]
    responses = list(db._firestore_api.write(iter(requests_)))
    assert responses[0].stream_id and responses[1].write_results[0].update_time
    assert requests.get(rest(mcle, project, "/w/1")).status_code == 200


@pytest.fixture(scope="module")
def enforced():
    yield from start({"MCLE_IAM": "enforce"})


def test_listen_is_authorized_and_faultable(db, mcle, project, enforced, monkeypatch):
    rule = {"cloud": "gcp", "op": "projects.databases.documents.listen", "resource": f"projects/{project}/*",
            "error": {"code": "PERMISSION_DENIED", "status": 403, "message": "injected"}, "times": 1}
    requests.post(f"{mcle}/_mcle/faults", json=rule).raise_for_status()
    database = f"projects/{project}/databases/(default)"
    listen = {"database": database, "add_target": {"target_id": 1, "documents": {
        "documents": [f"{database}/documents/a/b"]}}}
    with pytest.raises(ex.PermissionDenied, match="injected"):
        list(db._firestore_api.listen(iter([listen])))

    policy = {"policy": {"bindings": [{"role": "roles/datastore.user", "members": ["user:a@example.com"]}]}}
    requests.post(f"{enforced}/v1/projects/{project}:setIamPolicy", json=policy).raise_for_status()
    monkeypatch.setenv("FIRESTORE_EMULATOR_HOST", enforced.split("://")[1])
    guarded = firestore.Client(project=project)
    with pytest.raises(ex.PermissionDenied):
        list(guarded._firestore_api.listen(iter([listen])))
    guarded.close()
