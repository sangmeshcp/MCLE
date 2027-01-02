#!/usr/bin/env python3
"""A stand-in container CLI for tests. It records each call, and `run` starts a local process
that plays the container: a Lambda Runtime API client, an Fn function on a Unix socket, or a
workload, whose behaviour the image name and the environment choose."""

import base64
import http.client
import http.server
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
                     FAKE_VOLUMES=json.dumps(volumes), FAKE_ARGS=json.dumps(rest), FAKE_ID=cid)
    with open(os.path.join(HERE, cid + ".image"), "w") as f:
        f.write(image)
    with open(os.path.join(HERE, cid + ".log"), "w") as log:
        child = subprocess.Popen(
            [sys.executable, os.path.abspath(__file__), "--container"],
            env=child_env, stdout=log, stderr=log, stdin=subprocess.DEVNULL,
            start_new_session=True,
        )
    with open(os.path.join(HERE, cid + ".pid"), "w") as f:
        f.write(str(child.pid))
    print(cid)


# What the stand-in cluster's administrator kubeconfig holds: PEM-like text, not real keys.
K3S_PARTS = {"certificate-authority-data": b"fake-ca", "client-certificate-data": b"fake-cert",
             "client-key-data": b"fake-key"}


def cluster_exec(cid, argv):
    """`exec` in a k3s container: `kubectl get --raw=/readyz` fails while the file `notready`
    exists, and the kubeconfig k3s writes is made up."""
    if not alive(cid) or "k3s" not in read(cid + ".image"):
        sys.exit(f"no running cluster {cid}")
    if argv[0] == "kubectl":
        if os.path.exists(os.path.join(HERE, "notready")):
            sys.exit("the server is currently unable to handle the request")
        print("ok")
    elif argv == ["cat", "/etc/rancher/k3s/k3s.yaml"]:
        for name, value in K3S_PARTS.items():
            print(f"    {name}: {base64.b64encode(value).decode()}")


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
        if "IPAddress" in args[2]:
            print(read("ip", "127.0.0.1"))
        else:
            print("true" if alive(args[-1]) else "false")
    elif command == "exec":
        cluster_exec(args[1], args[2:])
    elif command == "logs":
        if "-f" in args:
            follow(args[-1])
        else:
            print(read(args[-1] + ".log"), end="")
    elif command == "wait":
        while alive(args[1]):
            time.sleep(0.02)
        image = read(args[1] + ".image")
        # A container that was removed did not exit by itself.
        print(read(args[1] + ".code", "137" if image else "0"))
    elif command == "ps" and "-q" in args:
        print("cfailed" if args[-1] == "label=" + read("failed", "none") else "")
    elif command == "ps":
        print(read("ps"), end="")
    elif command == "rm":
        time.sleep(float(read("slow-rm", "0")))
        for cid in args[3:]:
            if alive(cid):
                os.killpg(int(read(cid + ".pid")), signal.SIGKILL)
        record({"removed": args[3:]})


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
    if "AWS_LAMBDA_RUNTIME_API" not in os.environ:
        code = workload(image)
        with open(os.path.join(HERE, os.environ["FAKE_ID"] + ".code"), "w") as f:
            f.write(str(code))
        sys.exit(code)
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


def workload(image):
    """A long-running container or a task. It prints its environment and arguments, fetches the
    URLs that `FAKE_FETCH_*` variables name, then: `exit-N` in the image name exits with N,
    `flaky` fails the first time only, `serve` answers HTTP on `$PORT`, anything else sleeps."""
    print("env " + json.dumps(dict(os.environ)), flush=True)
    print("args " + os.environ["FAKE_ARGS"], flush=True)
    for name, target in sorted(os.environ.items()):
        if name.startswith("FAKE_FETCH_"):
            url = os.environ.get(target, target)
            try:
                print(f"fetched {name} " + fetch(url)[1], flush=True)
            except OSError as e:
                print(f"fetch {name} failed: {e}", flush=True)
    if "k3s" in image and os.path.exists(os.path.join(HERE, "k3s-fails")):
        print("level=fatal msg=\"failed to find cpuset cgroup\"", flush=True)
        return 1
    if "exit-" in image:
        time.sleep(float(os.environ.get("FAKE_DELAY", "0.2")))
        return int(image.rsplit("exit-", 1)[1].split(":")[0])
    if "flaky" in image:
        marker = os.path.join(HERE, "flaky-" + os.environ.get("FAKE_NAME", "x"))
        if not os.path.exists(marker):
            open(marker, "w").close()
            return 1
        return 0
    if "serve" in image:
        serve(int(os.environ["PORT"]))
    if "trino" in image:
        serve(int(os.environ["PORT"]), trino_handler)
    if "azure-functions" in image:
        serve(int(os.environ["ASPNETCORE_URLS"].rsplit(":", 1)[1]), functions_host)
    time.sleep(600)
    return 0


def functions_host(request):
    """The Azure Functions host: its master key, from the mounted secrets, opens the status, and
    the answer names the files it was given."""
    volumes = json.loads(os.environ["FAKE_VOLUMES"])
    with open(os.path.join(volumes["/azure-functions-host/Secrets"], "host.json")) as f:
        master = json.load(f)["masterKey"]["value"]
    if request.headers.get("x-functions-key") != master:
        return 401, {}
    if request.path == "/admin/host/status":
        return 200, {"state": "Running"}
    return 200, {"path": request.path, "files": sorted(os.listdir(volumes["/home/site/wwwroot"])),
                 "worker": os.environ["FUNCTIONS_WORKER_RUNTIME"], "greeting": os.environ.get("GREETING")}


def trino_handler(request):
    """Trino's statement protocol: a query answers in two steps with one row; `SELECT bad` fails
    and `SELECT slow` never ends."""
    sql = request.sent
    base = f"http://{request.headers.get('host')}/v1/statement"
    if request.command == "DELETE":
        return 200, {}
    if request.command == "POST":
        if "bad" in sql:
            return 200, {"error": {"errorName": "SYNTAX_ERROR", "message": "line 1: bad"}}
        return 200, {"nextUri": f"{base}/{'slow' if 'slow' in sql else 'q/1'}"}
    if request.path.endswith("slow"):
        time.sleep(0.05)
        return 200, {"nextUri": f"{base}/slow"}
    return 200, {"columns": [{"name": "n", "type": "bigint"}, {"name": "s", "type": "varchar(3)"}],
                 "data": [[1, 'a"b'], [2, None]], "stats": {"processedBytes": 12}}


def serve(port, handle_request=None):
    class Handler(http.server.BaseHTTPRequestHandler):
        def answer(self):
            body = self.rfile.read(int(self.headers.get("content-length") or 0)).decode()
            self.sent = body
            status, found = 200, {"method": self.command, "path": self.path, "body": body,
                                  "host": self.headers.get("host"), "env": dict(os.environ)}
            if handle_request:
                status, found = handle_request(self)
            out = json.dumps(found).encode()
            self.send_response(status)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(out)))
            self.end_headers()
            self.wfile.write(out)

        do_GET = do_POST = do_PUT = do_DELETE = do_PATCH = do_HEAD = do_OPTIONS = answer

        def log_message(self, fmt, *args):
            print(fmt % args, flush=True)

    class Server(http.server.ThreadingHTTPServer):
        # Several containers of one test take turns on a port.
        allow_reuse_address = True
        allow_reuse_port = True

    Server(("127.0.0.1", port), Handler).serve_forever()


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
