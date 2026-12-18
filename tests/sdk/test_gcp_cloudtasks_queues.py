# verifies(L2): gcp/cloudtasks: projects.locations.queues.create, projects.locations.queues.get, projects.locations.queues.list
# verifies(L2): gcp/cloudtasks: projects.locations.queues.patch, projects.locations.queues.delete
# verifies(L2): gcp/cloudtasks: projects.locations.queues.getIamPolicy, projects.locations.queues.setIamPolicy, projects.locations.queues.testIamPermissions
# verifies(L2): gcp/cloudtasks: projects.locations.queues.pause, projects.locations.queues.resume, projects.locations.queues.purge
import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import tasks_v2
from google.iam.v1 import policy_pb2
from google.protobuf import field_mask_pb2

PARENT = "projects/cq/locations/us-central1"


@pytest.fixture
def c(mcle):
    return tasks_v2.CloudTasksClient(
        transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))


def test_queue_lifecycle(c):
    q = c.create_queue(parent=PARENT, queue={"name": f"{PARENT}/queues/q1"})
    assert q.name == f"{PARENT}/queues/q1" and q.state == tasks_v2.Queue.State.RUNNING
    assert q.rate_limits.max_dispatches_per_second == 500 and q.retry_config.max_attempts == 100
    with pytest.raises(ex.Conflict):
        c.create_queue(parent=PARENT, queue={"name": f"{PARENT}/queues/q1"})
    c.create_queue(parent=PARENT, queue={"name": f"{PARENT}/queues/q2",
                                         "rate_limits": {"max_dispatches_per_second": 5}})

    assert c.get_queue(name=q.name).state == tasks_v2.Queue.State.RUNNING
    assert c.get_queue(name=f"{PARENT}/queues/q2").rate_limits.max_dispatches_per_second == 5
    with pytest.raises(ex.NotFound):
        c.get_queue(name=f"{PARENT}/queues/missing")

    assert sorted(x.name for x in c.list_queues(parent=PARENT)) == [f"{PARENT}/queues/q1", f"{PARENT}/queues/q2"]
    assert list(c.list_queues(parent="projects/cq/locations/europe-west1")) == []
    page = c.list_queues(request={"parent": PARENT, "page_size": 1})
    assert len(page.queues) == 1 and page.next_page_token
    assert len(list(c.list_queues(request={"parent": PARENT, "page_size": 1}))) == 2

    out = c.update_queue(request={
        "queue": {"name": q.name, "rate_limits": {"max_dispatches_per_second": 20}},
        "update_mask": field_mask_pb2.FieldMask(paths=["rate_limits.max_dispatches_per_second"])})
    assert out.rate_limits.max_dispatches_per_second == 20
    assert c.get_queue(name=q.name).rate_limits.max_dispatches_per_second == 20
    assert c.get_queue(name=q.name).retry_config.max_attempts == 100
    with pytest.raises(ex.NotFound):
        c.update_queue(request={"queue": {"name": f"{PARENT}/queues/missing"}})

    c.delete_queue(name=f"{PARENT}/queues/q2")
    with pytest.raises(ex.NotFound):
        c.get_queue(name=f"{PARENT}/queues/q2")
    with pytest.raises(ex.NotFound):
        c.delete_queue(name=f"{PARENT}/queues/q2")


def test_pause_resume_purge(c):
    q = c.create_queue(parent=PARENT, queue={"name": f"{PARENT}/queues/state"}).name
    assert c.pause_queue(name=q).state == tasks_v2.Queue.State.PAUSED
    assert c.get_queue(name=q).state == tasks_v2.Queue.State.PAUSED
    assert c.resume_queue(name=q).state == tasks_v2.Queue.State.RUNNING
    assert c.get_queue(name=q).state == tasks_v2.Queue.State.RUNNING

    assert not c.get_queue(name=q).purge_time
    c.pause_queue(name=q)
    c.create_task(parent=q, task={"http_request": {"url": "http://127.0.0.1:9/x"}})
    c.create_task(parent=q, task={"http_request": {"url": "http://127.0.0.1:9/y"}})
    assert len(list(c.list_tasks(parent=q))) == 2
    purged = c.purge_queue(name=q)
    assert purged.purge_time.timestamp() > 0 and purged.state == tasks_v2.Queue.State.PAUSED
    assert list(c.list_tasks(parent=q)) == []
    assert c.get_queue(name=q).purge_time.timestamp() > 0

    missing = f"{PARENT}/queues/none"
    for call in (c.pause_queue, c.resume_queue, c.purge_queue):
        with pytest.raises(ex.NotFound):
            call(name=missing)


def test_deleting_a_queue_drops_its_tasks(c):
    q = c.create_queue(parent=PARENT, queue={"name": f"{PARENT}/queues/recreate"}).name
    c.pause_queue(name=q)
    c.create_task(parent=q, task={"http_request": {"url": "http://127.0.0.1:9/x"}})
    c.delete_queue(name=q)
    c.create_queue(parent=PARENT, queue={"name": q})
    assert list(c.list_tasks(parent=q)) == []


def test_iam_policies(c):
    q = c.create_queue(parent=PARENT, queue={"name": f"{PARENT}/queues/iam"}).name
    perm = "cloudtasks.tasks.create"
    assert list(c.get_iam_policy(request={"resource": q}).bindings) == []
    # Once any policy exists in the sandbox the anonymous caller holds nothing, so only a subset is guaranteed.
    assert set(c.test_iam_permissions(request={"resource": q, "permissions": [perm]}).permissions) <= {perm}

    pol = policy_pb2.Policy(bindings=[policy_pb2.Binding(role="roles/cloudtasks.enqueuer", members=["user:a@example.com"])])
    out = c.set_iam_policy(request={"resource": q, "policy": pol})
    assert [(b.role, list(b.members)) for b in out.bindings] == [("roles/cloudtasks.enqueuer", ["user:a@example.com"])]
    assert [(b.role, list(b.members)) for b in c.get_iam_policy(request={"resource": q}).bindings] == [
        ("roles/cloudtasks.enqueuer", ["user:a@example.com"])]

    missing = f"{PARENT}/queues/none"
    with pytest.raises(ex.NotFound):
        c.get_iam_policy(request={"resource": missing})
    with pytest.raises(ex.NotFound):
        c.set_iam_policy(request={"resource": missing, "policy": pol})
    with pytest.raises(ex.NotFound):
        c.test_iam_permissions(request={"resource": missing, "permissions": [perm]})
