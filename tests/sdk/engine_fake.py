"""A stand-in container CLI whose containers are local processes that answer each engine's
readiness probe on the published ports. No real image is involved: it checks what MCLE asks of a
container engine, not what an image does."""

import json
import os
import signal
import socket
import subprocess
import sys
import threading
import time


def _state():
    return os.path.dirname(os.path.abspath(__file__))


def _record(entry):
    with open(os.path.join(_state(), "calls.jsonl"), "a") as f:
        f.write(json.dumps(entry) + "\n")


def _free():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def _greeting(image, port):
    """What a server says first on `port`, and what it answers a request with."""
    if "activemq" in image:
        return (b"\x00\x00\x00\x10\x01ActiveMQ\x00\x00\x00", b"") if port == 61616 else (b"", b"")
    if "rabbitmq" in image:
        return b"", b"\x01\x00\x00\x00\x00\x00\x00\x00" if port == 5672 else b""
    if "documentdb" in image:
        # An OP_MSG reply header and an empty document.
        reply = (26).to_bytes(4, "little") + (1).to_bytes(4, "little") * 2 + (2013).to_bytes(4, "little")
        return b"", reply + bytes(5) + (5).to_bytes(4, "little") + b"\x00"
    return b"", b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n"


def _serve(listener, image, port):
    first, answer = _greeting(image, port)

    def handle(conn):
        with conn:
            if first:
                conn.sendall(first)
            if conn.recv(4096) and answer:
                conn.sendall(answer)

    while True:
        conn, _ = listener.accept()
        threading.Thread(target=handle, args=(conn,), daemon=True).start()


def _container(image, ports):
    for host, inner in ports:
        s = socket.socket()
        s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        s.bind(("127.0.0.1", host))
        s.listen()
        threading.Thread(target=_serve, args=(s, image, inner), daemon=True).start()
    time.sleep(600)


def _run(args):
    ports, env, image = [], {}, None
    i = 0
    while i < len(args):
        a = args[i]
        if a == "-p":
            _, host, inner = args[i + 1].split(":")
            ports.append((int(host or _free()), int(inner)))
            i += 1
        elif a == "--label":
            i += 1
        elif a.startswith("--env-file="):
            with open(a.split("=", 1)[1]) as f:
                env = dict(line.split("=", 1) for line in f.read().splitlines())
        elif not a.startswith("-") and image is None:
            image = a
        i += 1
    child = subprocess.Popen(
        [sys.executable, os.path.abspath(__file__), "--container", image, json.dumps(ports)],
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        start_new_session=True)
    cid = f"c{child.pid}"
    with open(os.path.join(_state(), cid + ".json"), "w") as f:
        json.dump({"pid": child.pid, "ports": {str(c): h for h, c in ports}}, f)
    _record({"run": image, "env": env, "id": cid})
    print(cid)


def _load(cid):
    with open(os.path.join(_state(), cid + ".json")) as f:
        return json.load(f)


def _cli(args):
    _record({"argv": args})
    command = args[0]
    if command == "run":
        _run(args[2:])
    elif command == "port":
        print(f"127.0.0.1:{_load(args[1])['ports'][args[2].split('/')[0]]}")
    elif command == "inspect":
        print("true")
    elif command == "exec":
        _record({"stdin": sys.stdin.read()})
    elif command == "rm":
        for cid in args[3:]:
            try:
                os.killpg(_load(cid)["pid"], signal.SIGKILL)
            except OSError:
                pass


class Cli:
    """A copy of this file that the emulator runs as its container CLI."""

    def __init__(self, directory):
        self.path = directory / "docker"
        with open(__file__) as f:
            self.path.write_text(f"#!{sys.executable}\n" + f.read())
        self.path.chmod(0o755)
        self.log = directory / "calls.jsonl"

    def entries(self, key):
        if not self.log.exists():
            return []
        lines = [json.loads(line) for line in self.log.read_text().splitlines()]
        return [line for line in lines if key in line]

    def commands(self, start=""):
        lines = [" ".join(e["argv"]) for e in self.entries("argv")]
        return [line for line in lines if line.startswith(start)]

    def removed(self):
        return {cid for line in self.commands("rm -f -v") for cid in line.split()[3:]}


if __name__ == "__main__":
    if sys.argv[1:2] == ["--container"]:
        _container(sys.argv[2], json.loads(sys.argv[3]))
    else:
        _cli(sys.argv[1:])
