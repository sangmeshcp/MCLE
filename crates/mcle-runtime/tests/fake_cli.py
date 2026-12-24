#!/usr/bin/env python3
"""A stand-in container CLI for tests. It records each call, and `run` starts a local process
that plays the container: a Lambda Runtime API client, or an Fn function on a Unix socket."""

import http.client
import json
import os
import signal
import socket
import subprocess
import sys
import time
import urllib.parse

HERE = os.path.dirname(os.path.abspath(__file__))


def read(name, default=""):
    try:
        with open(os.path.join(HERE, name)) as f:
            return f.read()
    except OSError:
        return default


def record(entry):
    with open(os.path.join(HERE, "calls.jsonl"), "a") as f:
        f.write(json.dumps(entry) + "\n")


def alive(cid):
    try:
        with open(f"/proc/{int(read(cid + '.pid'))}/stat") as f:
            return f.read().rsplit(")", 1)[1].split()[0] != "Z"
    except (OSError, ValueError):
        return False


def run(args):
    env, volumes, image, rest = {}, {}, None, []
    i = 0
    while i < len(args):
        a = args[i]
        if image is not None:
            rest.append(a)
        elif a in ("--label", "-p", "-e"):
            i += 1
        elif a.startswith("--env-file="):
            path = a.split("=", 1)[1]
            record({"env_file_mode": os.stat(path).st_mode & 0o777})
            with open(path) as f:
                env = dict(line.split("=", 1) for line in f.read().splitlines())
        elif a.startswith("--volume="):
            source, target, mode = a.split("=", 1)[1].rsplit(":", 2)
            volumes[target] = source
        elif not a.startswith("-"):
            image = a
        i += 1
    record({"env": env})
    if "noentry" in image:
        # As the real CLIs do: the container exists, and only then does starting it fail.
        with open(os.path.join(HERE, "failed"), "w") as f:
            f.write(next(a for a in args if a.startswith("mcle.start=")))
        sys.exit("exec: no such file or directory")
    cid = f"c{os.getpid()}"
    child_env = dict(env, PATH=os.environ.get("PATH", ""), FAKE_IMAGE=image,
                     FAKE_VOLUMES=json.dumps(volumes), FAKE_ARGS=json.dumps(rest))
    with open(os.path.join(HERE, cid + ".log"), "w") as log:
        child = subprocess.Popen(
            [sys.executable, os.path.abspath(__file__), "--container"],
            env=child_env, stdout=log, stderr=log, stdin=subprocess.DEVNULL,
            start_new_session=True,
        )
    with open(os.path.join(HERE, cid + ".pid"), "w") as f:
        f.write(str(child.pid))
    print(cid)


def follow(cid):
    with open(os.path.join(HERE, cid + ".log")) as f:
        while True:
            line = f.readline()
            if line:
                sys.stdout.write(line)
                sys.stdout.flush()
            elif not alive(cid):
                return
            else:
                time.sleep(0.01)


def cli(args):
    record({"argv": args})
    command = args[0]
    if command == "run":
        run(args[2:])
    elif command == "network":
        if args[1] == "inspect":
            print(read("gateway", "127.0.0.1"))
        elif args[1] == "ls":
            print(read("networks"), end="")
    elif command == "image":
        sys.exit(0 if args[-1] in read("present").split() else 1)
    elif command == "pull":
        config = os.environ.get("DOCKER_CONFIG", "")
        with open(os.path.join(config, "config.json")) as f:
            record({"pull_config": json.load(f), "authfile": os.environ.get("REGISTRY_AUTH_FILE")})
    elif command == "inspect":
        print(read("ip", "127.0.0.1") if "IPAddress" in args[2] else "true")
    elif command == "logs":
        if "-f" in args:
            follow(args[-1])
        else:
            print(read(args[-1] + ".log"), end="")
    elif command == "wait":
        while alive(args[1]):
            time.sleep(0.02)
        print(0)
    elif command == "ps" and "-q" in args:
        print("cfailed" if args[-1] == "label=" + read("failed", "none") else "")
    elif command == "ps":
        print(read("ps"), end="")
    elif command == "rm":
        for cid in args[3:]:
            if alive(cid):
                os.killpg(int(read(cid + ".pid")), signal.SIGKILL)


def fetch(url, method="GET", body=None):
    u = urllib.parse.urlsplit(url)
    conn = http.client.HTTPConnection(u.hostname, u.port, timeout=10)
    conn.request(method, u.path or "/", body=body)
    r = conn.getresponse()
    return r.status, r.read().decode("utf-8", "replace")


def handle(event):
    out = {"event": event, "env": dict(os.environ), "args": json.loads(os.environ["FAKE_ARGS"])}
    if isinstance(event, dict):
        if "sleep" in event:
            time.sleep(event["sleep"])
        if "fetch" in event:
            url = os.environ["AWS_ENDPOINT_URL"] + event["fetch"]
            out["status"], out["body"] = fetch(url, event.get("method", "GET"), event.get("data"))
    return out


def container():
    image = os.environ["FAKE_IMAGE"]
    print(f"started {image}", flush=True)
    if "noric" in image:
        time.sleep(60)
        return
    if "FN_LISTENER" in os.environ:
        return fn()
    host, port = os.environ["AWS_LAMBDA_RUNTIME_API"].rsplit(":", 1)
    conn = http.client.HTTPConnection(host, int(port))
    while True:
        conn.request("GET", "/2018-06-01/runtime/invocation/next")
        r = conn.getresponse()
        rid, event = r.headers["Lambda-Runtime-Aws-Request-Id"], json.loads(r.read())
        print(f"got {rid}", flush=True)
        out = json.dumps(handle(event))
        conn.request("POST", f"/2018-06-01/runtime/invocation/{rid}/response", out)
        conn.getresponse().read()


def fn():
    listener = os.environ["FN_LISTENER"].removeprefix("unix:")
    volumes = json.loads(os.environ["FAKE_VOLUMES"])
    path = os.path.join(volumes[os.path.dirname(listener)], os.path.basename(listener))
    if "escape" in os.environ["FAKE_IMAGE"]:
        # A socket of the host, outside the directory the function was given.
        os.symlink(os.path.join(HERE, "host.sock"), path)
        time.sleep(60)
        return
    server = socket.socket(socket.AF_UNIX)
    server.bind(path + ".real")
    server.listen()
    os.symlink(os.path.basename(path) + ".real", path)
    while True:
        conn, _ = server.accept()
        f = conn.makefile("rwb")
        request = f.readline().decode().split()
        headers = {}
        while (line := f.readline().decode().strip()):
            k, v = line.split(":", 1)
            headers[k.lower()] = v.strip()
        body = f.read(int(headers.get("content-length", 0))).decode()
        status = 502 if body == "fail" else 200
        out = json.dumps({"path": request[1], "body": body, "headers": headers,
                          "env": dict(os.environ)}).encode()
        f.write(f"HTTP/1.1 {status} x\r\nContent-Length: {len(out)}\r\n\r\n".encode() + out)
        f.flush()
        conn.close()


if __name__ == "__main__":
    if sys.argv[1:] == ["--container"]:
        container()
    else:
        cli(sys.argv[1:])
