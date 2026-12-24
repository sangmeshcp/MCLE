"""An emulator with the stand-in container CLI, for tests of container workloads."""
import atexit
import json
import os
import shutil
import socket
import sys
import time
import urllib.request

import pytest
from conftest import ROOT, start

FAKE = os.path.join(ROOT, "crates", "mcle-runtime", "tests", "fake_cli.py")
linux = pytest.mark.skipif(sys.platform != "linux", reason="the stand-in CLI reads /proc")


class Emulator:
    def __init__(self, tmp_path, env):
        cli = tmp_path / "docker"
        shutil.copy(FAKE, cli)
        cli.chmod(0o755)
        self.log = tmp_path / "calls.jsonl"
        self.server = start({"MCLE_SIDECARS": str(cli), **env})
        self.url = next(self.server)
        # A test that fails inside `for mcle in emulator(..)` never reaches `stop`.
        atexit.register(lambda: self.server and next(self.server, None))

    def calls(self):
        if not self.log.exists():
            return []
        return [json.loads(line) for line in self.log.read_text().splitlines()]

    def commands(self, start_with=""):
        lines = [" ".join(c["argv"]) for c in self.calls() if "argv" in c]
        return [line for line in lines if line.startswith(start_with)]

    def removed(self):
        return [line.split()[3:] for line in self.commands("rm -f -v")]

    def post(self, path, body=None):
        req = urllib.request.Request(f"{self.url}{path}", data=body, method="POST")
        with urllib.request.urlopen(req) as r:
            return r.read()

    def state(self):
        with urllib.request.urlopen(f"{self.url}/_mcle/state/export") as r:
            return r.read()

    def stop(self):
        """Stops the emulator and checks that it left no container and no network behind."""
        if self.server is None:
            return
        next(self.server, None)
        self.server = None
        ran = len(self.commands("run "))
        removed = {c for ids in self.removed() for c in ids}
        assert len(removed) >= ran, self.commands()
        assert len(self.commands("network rm")) == len(self.commands("network create"))


def emulator(tmp_path, env=None):
    e = Emulator(tmp_path, env or {})
    yield e
    e.stop()


def until(check, what, seconds=20):
    """Waits until `check` returns something true, which it returns."""
    deadline = time.time() + seconds
    while True:
        got = check()
        if got:
            return got
        assert time.time() < deadline, f"timed out waiting for {what}: {got!r}"
        time.sleep(0.05)


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def fetch(url, host, path="/", method="GET", body=None, headers=None):
    """A request to the emulator for another host name; returns `(status, text)`."""
    req = urllib.request.Request(f"{url}{path}", data=body, method=method,
                                 headers={"Host": host, **(headers or {})})
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            return r.status, r.read().decode()
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode()
