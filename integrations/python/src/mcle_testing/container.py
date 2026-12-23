"""MCLE in a container. Needs the ``testcontainers`` extra and Docker."""

from __future__ import annotations

import socket
import time

from .client import Client, McleError


def _free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class Container:
    """Runs ``image`` with its HTTP port on the same number inside and outside, so that URLs
    MCLE generates work from the host. Wire protocol ports are not published."""

    def __init__(self, image, args=(), timeout=60):
        try:
            from testcontainers.core.container import DockerContainer
        except ImportError:
            raise McleError("install the testcontainers extra of mcle-testing") from None
        port = _free_port()
        self._container = DockerContainer(image).with_bind_ports(port, port)
        self._container.with_env("MCLE_ENDPOINT", f"http://localhost:{port}")
        self._container.with_command(" ".join(["start", "--port", str(port), *args]))
        self._container.start()
        url = f"http://{self._container.get_container_host_ip()}:{port}"
        self.client = Client(url, owned=True)
        deadline = time.monotonic() + timeout
        while True:
            try:
                self.client._call("GET", "ready", timeout=2)
                return
            except McleError as e:
                if time.monotonic() > deadline:
                    self.stop()
                    raise McleError(f"container not ready after {timeout}s: {e}") from None
                time.sleep(0.2)

    def wire_env(self):
        return {}

    def stop(self):
        self._container.stop()
