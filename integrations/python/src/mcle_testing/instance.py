"""Starts and stops an ``mcle`` process."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from .client import Client, McleError


def find_binary():
    binary = os.environ.get("MCLE_BIN") or shutil.which("mcle")
    if not binary:
        raise McleError("no mcle binary: set MCLE_BIN, put mcle on PATH, or set MCLE_ENDPOINT")
    return binary


class Instance:
    """``mcle start`` on free ports. ``client`` talks to it; ``stop()`` ends it."""

    def __init__(self, binary=None, args=(), timeout=30):
        self._dir = tempfile.TemporaryDirectory(prefix="mcle-test-")
        root = Path(self._dir.name)
        port_file = root / "ports.json"
        log = root / "mcle.log"
        env = dict(os.environ)
        # A private CA, so parallel instances do not race to create the shared one.
        env.setdefault("MCLE_CA_DIR", str(root / "ca"))
        command = [binary or find_binary(), "start", "--port", "0", "--port-file", str(port_file)]
        for wire in ("kafka", "amqp", "registry", "dns"):
            command += [f"--{wire}-port", "0"]
        try:
            with log.open("wb") as out:
                self._process = subprocess.Popen(
                    command + list(args), stdin=subprocess.DEVNULL, stdout=out, stderr=out, env=env
                )
        except OSError as e:
            self._dir.cleanup()
            raise McleError(f"cannot run mcle: {e}") from None
        deadline = time.monotonic() + timeout
        try:
            while True:
                if self._process.poll() is not None:
                    raise McleError(f"mcle exited with {self._process.returncode}")
                try:
                    self.ports = json.loads(port_file.read_text())
                    url = f"http://127.0.0.1:{self.ports['http']}"
                    client = Client(url, owned=True, ca_path=str(Path(env["MCLE_CA_DIR"]) / "ca.pem"))
                    client._call("GET", "ready", timeout=2)
                    break
                except (OSError, ValueError, McleError):
                    if time.monotonic() > deadline:
                        raise McleError(f"mcle was not ready after {timeout}s") from None
                    time.sleep(0.02)
        except McleError as e:
            tail = log.read_text(errors="replace")[-2000:]
            self.stop()
            raise McleError(f"{e}\n{tail}") from None
        self.client = client

    def wire_env(self):
        """Addresses of the Kafka, AMQP, registry and DNS listeners."""
        out = {}
        for key, name, scheme in (
            ("kafka", "MCLE_KAFKA_BOOTSTRAP", ""),
            ("amqp", "MCLE_AMQP_ENDPOINT", "amqp://"),
            ("registry", "MCLE_REGISTRY", ""),
            ("dns", "MCLE_DNS", ""),
        ):
            if self.ports.get(key):
                out[name] = f"{scheme}127.0.0.1:{self.ports[key]}"
        return out

    def stop(self):
        if self._process.poll() is None:
            self._process.terminate()
            try:
                self._process.wait(10)
            except subprocess.TimeoutExpired:
                self._process.kill()
                self._process.wait()
        self._dir.cleanup()
