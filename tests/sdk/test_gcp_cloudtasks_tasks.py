# verifies(L2): gcp/cloudtasks: projects.locations.queues.tasks.create, projects.locations.queues.tasks.get
# verifies(L2): gcp/cloudtasks: projects.locations.queues.tasks.list, projects.locations.queues.tasks.delete
# verifies(L2): gcp/cloudtasks: projects.locations.queues.tasks.run
import threading
import time
from http.server import BaseHTTPRequestHandler, HTTPServer

import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import tasks_v2
from google.protobuf import timestamp_pb2


@pytest.fixture
def c(mcle):
    return tasks_v2.CloudTasksClient(
        transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))


@pytest.fixture
def hook():
    seen, fail = [], {"n": 0}

    class Hook(BaseHTTPRequestHandler):
        def do_POST(self):
            body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
            seen.append((self.path, self.headers, body))
            code = 500 if fail["n"] > 0 else 200
            fail["n"] -= 1
            self.send_response(code)
            self.end_headers()

        do_PUT = do_POST

        def log_message(self, *a):
            pass

    srv = HTTPServer(("127.0.0.1", 0), Hook)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    yield f"http://127.0.0.1:{srv.server_port}", seen, fail
    srv.shutdown()


def wait(cond, secs=5):
    end = time.time() + secs
    while time.time() < end and not cond():
        time.sleep(0.05)
    return cond()


def test_tasks_dispatch_retry_and_schedule(c, hook):
    url, seen, fail = hook
    parent = "projects/ct/locations/us-central1"
    q = c.create_queue(parent=parent, queue={"name": f"{parent}/queues/work",
                                             "retry_config": {"min_backoff": {"nanos": 50_000_000}, "max_attempts": 5}}).name
    fail["n"] = 2
    t = c.create_task(parent=q, task={"http_request": {
        "url": f"{url}/run", "http_method": tasks_v2.HttpMethod.PUT, "body": b"payload",
        "headers": {"Content-Type": "text/plain"}}})
    assert t.name.startswith(f"{q}/tasks/") and t.http_request.url == f"{url}/run"
    assert wait(lambda: len(seen) == 3)
    path, headers, body = seen[-1]
    assert path == "/run" and body == b"payload" and headers["X-CloudTasks-QueueName"] == "work"
    assert headers["X-CloudTasks-TaskRetryCount"] == "2"
    assert wait(lambda: not list(c.list_tasks(parent=q)))

    later = timestamp_pb2.Timestamp(seconds=int(time.time()) + 3600)
    named = f"{q}/tasks/later"
    c.create_task(parent=q, task={"name": named, "schedule_time": later, "http_request": {"url": f"{url}/later"}})
    with pytest.raises(ex.Conflict):
        c.create_task(parent=q, task={"name": named, "http_request": {"url": f"{url}/later"}})
    got = c.get_task(request={"name": named, "response_view": tasks_v2.Task.View.FULL})
    assert got.schedule_time.timestamp() == later.seconds and got.dispatch_count == 0
    assert got.view == tasks_v2.Task.View.FULL
    assert [x.name for x in c.list_tasks(parent=q)] == [named]
    time.sleep(0.3)
    assert not any(p == "/later" for p, _, _ in seen)
    c.run_task(name=named)
    assert wait(lambda: any(p == "/later" for p, _, _ in seen))

    c.create_task(parent=q, task={"name": f"{q}/tasks/gone", "schedule_time": later, "http_request": {"url": f"{url}/x"}})
    c.delete_task(name=f"{q}/tasks/gone")
    with pytest.raises(ex.NotFound):
        c.get_task(name=f"{q}/tasks/gone")


def test_paused_queues_hold_tasks(c, hook):
    url, seen, _ = hook
    parent = "projects/ct/locations/us-central1"
    q = c.create_queue(parent=parent, queue={"name": f"{parent}/queues/held"}).name
    c.pause_queue(name=q)
    c.create_task(parent=q, task={"http_request": {"url": f"{url}/held"}})
    time.sleep(0.4)
    assert seen == []
    c.resume_queue(name=q)
    assert wait(lambda: len(seen) == 1)
    c.pause_queue(name=q)
    c.create_task(parent=q, task={"http_request": {"url": f"{url}/held"}})
    c.purge_queue(name=q)
    assert list(c.list_tasks(parent=q)) == []
    with pytest.raises(ex.NotFound):
        c.create_task(parent=f"{parent}/queues/none", task={"http_request": {"url": url}})
