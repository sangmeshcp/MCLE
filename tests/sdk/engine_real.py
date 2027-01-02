"""Helpers for tests that run engine images on a real container engine (the `sidecars` CI job
sets MCLE_TEST_SIDECARS)."""

import os
import subprocess
import time

from conftest import start

REAL = os.environ.get("MCLE_TEST_SIDECARS")


def cli(*args):
    out = subprocess.run([REAL, *args], capture_output=True, text=True)
    return out.stdout + out.stderr


def containers():
    return cli("ps", "-aq", "--filter", "label=mcle.sidecar=1").split()


def logs():
    return "\n".join(f"--- {c}\n{cli('logs', '--tail', '60', c)}" for c in containers())


def published(host_port, inner):
    """The host port of `inner` on the container that publishes `host_port`."""
    for c in containers():
        ports = cli("port", c)
        if f":{host_port}\n" in ports:
            return c, int(cli("port", c, f"{inner}/tcp").splitlines()[0].rsplit(":", 1)[1])
    raise AssertionError(f"no container publishes port {host_port}\n{logs()}")


def eventually(check, seconds=90):
    deadline = time.time() + seconds
    while True:
        try:
            return check()
        except Exception as e:
            if time.time() > deadline:
                raise AssertionError(f"{e!r}\n{logs()}") from e
            time.sleep(2)


def server():
    running = start({"MCLE_SIDECARS": REAL, "MCLE_SIDECAR_TIMEOUT": "300"})
    try:
        yield next(running)
    finally:
        next(running, None)
