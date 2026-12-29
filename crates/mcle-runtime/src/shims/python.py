import base64
import importlib
import json
import os
import sys
import time
import traceback
import types
import urllib.parse
import urllib.request

API = "http://" + os.environ["AWS_LAMBDA_RUNTIME_API"] + "/2018-06-01/runtime"
FLAVOR = os.environ.get("MCLE_SHIM_FLAVOR", "lambda")
ROOT = os.environ.get("LAMBDA_TASK_ROOT") or os.getcwd()
sys.path.insert(0, ROOT)
os.chdir(ROOT)


def post(path, body, headers=None):
    data = body if isinstance(body, bytes) else json.dumps(body).encode()
    req = urllib.request.Request(API + path, data=data, method="POST", headers=headers or {})
    urllib.request.urlopen(req).read()


def error_body(e):
    return {
        "errorMessage": str(e),
        "errorType": type(e).__name__,
        "stackTrace": traceback.format_list(traceback.extract_tb(e.__traceback__)[1:]),
    }


def to_json_bytes(v):
    if v is None:
        return b"null"
    return json.dumps(v, default=str).encode()


def load_module(path):
    name = path.replace("/", ".")
    if name.endswith(".py"):
        name = name[:-3]
    return importlib.import_module(name)


class LambdaContext:
    def __init__(self, rid, deadline, arn):
        self.aws_request_id = rid
        self.invoked_function_arn = arn
        self.function_name = os.environ.get("AWS_LAMBDA_FUNCTION_NAME", "")
        self.function_version = os.environ.get("AWS_LAMBDA_FUNCTION_VERSION", "$LATEST")
        self.memory_limit_in_mb = os.environ.get("AWS_LAMBDA_FUNCTION_MEMORY_SIZE", "128")
        self.log_group_name = os.environ.get("AWS_LAMBDA_LOG_GROUP_NAME", "")
        self.log_stream_name = os.environ.get("AWS_LAMBDA_LOG_STREAM_NAME", "")
        self.identity = None
        self.client_context = None
        self._deadline = deadline

    def get_remaining_time_in_millis(self):
        return max(0, self._deadline - int(time.time() * 1000))


def lambda_handler():
    handler = os.environ["_HANDLER"]
    mod, _, fn = handler.rpartition(".")
    func = getattr(load_module(mod), fn)

    def run(body, ctx):
        event = json.loads(body) if body else {}
        return to_json_bytes(func(event, ctx))

    return run


# HTTP flavours receive {"method","path","query","headers","body"} with a base64 body and
# answer {"status","headers","body"} the same way.
class Headers(dict):
    def __init__(self, items):
        super().__init__({k.lower(): v for k, v in items.items()})

    def get(self, k, default=None):
        return super().get(k.lower(), default)

    def __getitem__(self, k):
        return super().__getitem__(k.lower())

    def __contains__(self, k):
        return super().__contains__(k.lower())


class Args(dict):
    def to_dict(self, flat=True):
        return dict(self) if flat else {k: self.getlist(k) for k in self}

    def getlist(self, k):
        v = self.get(k)
        return [] if v is None else [v]


class HttpRequest:
    def __init__(self, req):
        self.method = req["method"]
        self.path = req["path"]
        self.args = Args(req.get("query") or {})
        self.params = self.args
        self.headers = Headers(req.get("headers") or {})
        self._body = base64.b64decode(req.get("body") or "")
        self.url = req.get("url", self.path)
        self.route_params = req.get("route_params") or {}
        self.mimetype = (self.headers.get("content-type") or "").split(";")[0]
        self.content_type = self.headers.get("content-type")

    @property
    def data(self):
        return self._body

    def get_data(self, as_text=False, **_):
        return self._body.decode() if as_text else self._body

    def get_body(self):
        return self._body

    def get_json(self, silent=False, force=False, **_):
        try:
            return json.loads(self._body or b"null")
        except ValueError:
            if silent:
                return None
            raise ValueError("HTTP request does not contain valid JSON data.")

    @property
    def json(self):
        return self.get_json(silent=True)

    @property
    def form(self):
        return Args(urllib.parse.parse_qsl(self._body.decode(errors="replace")))


class HttpResponse:
    def __init__(self, body=None, status_code=200, headers=None, mimetype=None, charset="utf-8", **_):
        if isinstance(body, str):
            body = body.encode(charset)
        self._body = body or b""
        self.status_code = status_code
        self.headers = dict(headers or {})
        if mimetype:
            self.headers.setdefault("Content-Type", mimetype)
        self.mimetype = mimetype

    def get_body(self):
        return self._body


def http_answer(v):
    status, headers = 200, {}
    if isinstance(v, tuple):
        v, *rest = v
        for r in rest:
            if isinstance(r, int):
                status = r
            elif isinstance(r, dict):
                headers.update(r)
    if isinstance(v, HttpResponse):
        status, body = v.status_code, v.get_body()
        headers.update(v.headers)
    elif hasattr(v, "status_code") and hasattr(v, "get_data"):
        status, body = v.status_code, v.get_data()
        headers.update(dict(v.headers))
    elif isinstance(v, (dict, list)):
        body = json.dumps(v).encode()
        headers.setdefault("Content-Type", "application/json")
    elif isinstance(v, bytes):
        body = v
    elif v is None:
        body = b""
    else:
        body = str(v).encode()
        headers.setdefault("Content-Type", "text/html; charset=utf-8")
    return to_json_bytes({"status": status, "headers": headers, "body": base64.b64encode(body).decode()})


class CloudEvent(dict):
    def __init__(self, attributes, data):
        super().__init__(attributes)
        self.data = data

    def get_attributes(self):
        return dict(self)

    def get_data(self):
        return self.data


def gcf_handler():
    registry = {}
    ff = types.ModuleType("functions_framework")

    def register(kind):
        def deco(fn):
            registry[fn.__name__] = (kind, fn)
            return fn

        return deco

    ff.http = register("http")
    ff.cloud_event = register("cloudevent")
    ff.typed = lambda *a, **k: (a[0] if a and callable(a[0]) else register("http"))
    sys.modules["functions_framework"] = ff
    mod = load_module(os.environ.get("MCLE_SOURCE", "main.py"))
    target = os.environ["FUNCTION_TARGET"]
    kind, fn = registry.get(target) or (os.environ.get("FUNCTION_SIGNATURE_TYPE", "http"), getattr(mod, target))

    def run(body, _ctx):
        req = json.loads(body)
        if req.get("event") is not None:
            ev = req["event"]
            if kind == "cloudevent":
                attrs = {k: v for k, v in ev.items() if k != "data"}
                fn(CloudEvent(attrs, ev.get("data")))
            else:
                fn(ev.get("data"), types.SimpleNamespace(**{k: v for k, v in ev.items() if k != "data"}))
            return http_answer("OK")
        return http_answer(fn(HttpRequest(req)))

    return run


def azure_handler():
    routes = []
    az = types.ModuleType("azure")
    func = types.ModuleType("azure.functions")
    az.functions = func

    class AuthLevel:
        ANONYMOUS, FUNCTION, ADMIN = "anonymous", "function", "admin"

    class FunctionApp:
        def __init__(self, http_auth_level=None, **_):
            pass

        def route(self, route=None, methods=None, auth_level=None, **_):
            def deco(fn):
                routes.append(((route or fn.__name__).strip("/"), [m.upper() for m in (methods or [])], fn))
                return fn

            return deco

        def function_name(self, name, **_):
            return lambda fn: fn

        def __getattr__(self, _name):
            return lambda *a, **k: (lambda fn: fn)

    func.HttpRequest, func.HttpResponse, func.AuthLevel = HttpRequest, HttpResponse, AuthLevel
    func.FunctionApp, func.Context = FunctionApp, object
    sys.modules["azure"], sys.modules["azure.functions"] = az, func

    if os.path.exists(os.path.join(ROOT, "function_app.py")):
        load_module("function_app")
    for d in sorted(os.listdir(ROOT)):
        spec = os.path.join(ROOT, d, "function.json")
        if not os.path.isfile(spec):
            continue
        with open(spec) as f:
            conf = json.load(f)
        trig = next((b for b in conf.get("bindings", []) if b.get("type") == "httpTrigger"), None)
        if trig is None:
            continue
        mod = load_module(d + "." + conf.get("scriptFile", "__init__.py")[:-3])
        fn = getattr(mod, conf.get("entryPoint", "main"))
        routes.append(((trig.get("route") or d).strip("/"), [m.upper() for m in trig.get("methods", [])], fn))

    def match(pattern, path):
        pp, ps = pattern.split("/"), path.strip("/").split("/")
        if len(pp) != len(ps):
            return None
        params = {}
        for a, b in zip(pp, ps):
            if a.startswith("{") and a.endswith("}"):
                params[a[1:-1].split(":")[0].rstrip("?")] = b
            elif a.lower() != b.lower():
                return None
        return params

    def run(body, _ctx):
        req = json.loads(body)
        for pattern, methods, fn in routes:
            params = match(pattern, req["route"])
            if params is not None and (not methods or req["method"] in methods):
                req["route_params"] = params
                return http_answer(fn(HttpRequest(req)))
        return http_answer(("", 404))

    return run


def ow_handler():
    import importlib.util

    path = os.path.join(ROOT, os.environ.get("MCLE_SOURCE", "main.py"))
    spec = importlib.util.spec_from_file_location("mcle_action", path)
    mod = importlib.util.module_from_spec(spec)
    sys.modules["mcle_action"] = mod
    spec.loader.exec_module(mod)
    fn = getattr(mod, os.environ.get("_HANDLER") or "main")

    def run(body, _ctx):
        return to_json_bytes(fn(json.loads(body)))

    return run


def main():
    try:
        handler = {"lambda": lambda_handler, "gcf": gcf_handler, "azure": azure_handler, "ow": ow_handler}[FLAVOR]()
    except Exception as e:
        print(traceback.format_exc(), file=sys.stderr)
        err = error_body(e)
        err["errorType"] = "Runtime.ImportModuleError" if isinstance(e, (ImportError, AttributeError)) else err["errorType"]
        post("/init/error", err, {"Lambda-Runtime-Function-Error-Type": err["errorType"]})
        sys.exit(1)
    while True:
        r = urllib.request.urlopen(API + "/invocation/next")
        rid = r.headers["Lambda-Runtime-Aws-Request-Id"]
        deadline = int(r.headers.get("Lambda-Runtime-Deadline-Ms") or 0)
        ctx = LambdaContext(rid, deadline, r.headers.get("Lambda-Runtime-Invoked-Function-Arn", ""))
        body = r.read()
        try:
            out = handler(body, ctx)
        except Exception as e:
            print(traceback.format_exc(), file=sys.stderr, end="")
            err = error_body(e)
            err["requestId"] = rid
            post(f"/invocation/{rid}/error", err, {"Lambda-Runtime-Function-Error-Type": "Unhandled"})
            continue
        post(f"/invocation/{rid}/response", out)


main()
