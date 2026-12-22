"""Client for the MCLE management API (``/_mcle``)."""

from __future__ import annotations

import json
import urllib.error
import urllib.parse
import urllib.request
import warnings
from collections import Counter
from dataclasses import dataclass
from datetime import timedelta

DEFAULT_SANDBOX = "default"
SANDBOX_HEADER = "x-mcle-sandbox"

# Never send management calls through an HTTP proxy from the environment.
_HTTP = urllib.request.build_opener(urllib.request.ProxyHandler({}))


class McleError(RuntimeError):
    pass


@dataclass(frozen=True)
class Gap:
    cloud: str
    service: str
    op: str
    level: str
    status: int
    calls: int

    def __str__(self):
        why = "not implemented" if self.level == "L0" else "stored only (L1)"
        return f"{self.cloud}/{self.service}/{self.op}: {why}, {self.calls} call(s)"


def _is_gap(entry, level):
    # MCLE records unknown services and refused options as L0.
    if entry["level"] == "L0":
        return True
    return level == "L2" and entry["level"] == "L1" and entry["plane"] == "Data"


class Client:
    """Talks to one MCLE instance.

    ``owned`` says that this process started the instance, so every call it records comes
    from the current test run. On a shared instance only the default sandbox (or, for a
    :class:`Sandbox`, that sandbox) is read and judged.
    """

    def __init__(self, url, *, owned=False, ca_path=None):
        self.url = url.rstrip("/")
        self.owned = owned
        self.ca_path = ca_path
        self._seen = {}
        self._baseline = set()
        self._faults_before = None
        # None means the whole instance.
        self._scopes = None if owned else [DEFAULT_SANDBOX]

    def _call(self, method, path, *, query=None, body=None, sandbox=None, timeout=30):
        url = f"{self.url}/_mcle/{path}"
        if query:
            url += "?" + urllib.parse.urlencode(query)
        data = None if body is None else json.dumps(body).encode()
        req = urllib.request.Request(url, data=data, method=method)
        req.add_header("content-type", "application/json")
        if sandbox:
            req.add_header(SANDBOX_HEADER, sandbox)
        try:
            with _HTTP.open(req, timeout=timeout) as res:
                raw = res.read()
        except urllib.error.HTTPError as e:
            detail = e.read().decode(errors="replace").strip()
            raise McleError(f"{method} /_mcle/{path}: HTTP {e.code}: {detail}") from None
        except OSError as e:
            raise McleError(f"{method} /_mcle/{path}: {e}") from None
        return json.loads(raw) if raw else None

    def _each_scope(self):
        return [None] if self._scopes is None else self._scopes

    def _rows(self, path, filters):
        query = {k: v for k, v in filters.items() if v is not None}
        rows = []
        for scope in self._each_scope():
            rows.extend(self._call("GET", path, query=query, sandbox=scope))
        return rows

    def messages(self, service=None, name=None, cloud=None, limit=None):
        """Queue and stream contents, read without consuming them."""
        return self._rows("messages", dict(service=service, name=name, cloud=cloud, limit=limit))

    def invocations(self, service=None, name=None, cloud=None, limit=None):
        """Function calls with payload, result, error and logs."""
        return self._rows("invocations", dict(service=service, name=name, cloud=cloud, limit=limit))

    def mailbox(self):
        """Email and SMS the emulator captured and did not send, oldest first."""
        return self._rows("mailbox", {})

    def requests(self, **filters):
        """Recent API calls; filters are those of ``GET /_mcle/requests``."""
        rows = self._rows("requests", filters)
        return sorted(rows, key=lambda r: r["time"])

    def reset(self):
        """Delete resources and recorded calls. Calls made so far are still judged."""
        self._collect()
        for scope in self._each_scope():
            self._call("POST", "reset", sandbox=scope)
        self._baseline.clear()

    def advance_clock(self, by):
        """Move the emulator's clock forward (seconds or timedelta). Affects the whole
        instance and cannot be undone. The instance needs ``MCLE_CLOCK=fixed:<time>``."""
        seconds = by.total_seconds() if isinstance(by, timedelta) else by
        before = self._call("POST", "clock/advance", body={"ms": 0})["now"]
        after = self._call("POST", "clock/advance", body={"ms": int(seconds * 1000)})["now"]
        # The real clock ignores the request without saying so. Times are whole seconds, so
        # very short advances cannot be checked.
        if seconds >= 2 and after - before < seconds - 1:
            raise McleError(
                "the clock did not move: start the instance with --clock fixed:<RFC 3339 time> "
                "(or MCLE_CLOCK)"
            )

    def faults(self, *rules):
        """Add fault rules (dicts as in ``--faults``) and return all rules. Rules apply to
        the whole instance."""
        if rules:
            if self._faults_before is None:
                self._faults_before = self._call("GET", "faults")
            self._call("POST", "faults", body=list(rules))
        return self._call("GET", "faults")

    def clear_faults(self):
        if self._faults_before is None:
            self._faults_before = self._call("GET", "faults")
        self._call("DELETE", "faults")

    def _restore_faults(self):
        if self._faults_before is not None:
            self._call("PUT", "faults", body=self._faults_before)
            self._faults_before = None

    def _entries(self, scope):
        return self._call("GET", "report", query={"format": "json"}, sandbox=scope)["entries"]

    def _collect(self):
        for scope in self._each_scope():
            for e in self._entries(scope):
                if e["request_id"] not in self._baseline:
                    self._seen[e["request_id"]] = e

    def gaps(self, level="L2"):
        """Calls that were not emulated at ``level`` (``"L1"`` or ``"L2"``)."""
        level = level.upper()
        if level not in ("L1", "L2"):
            raise ValueError(f"level must be L1 or L2, not {level!r}")
        self._collect()
        return _group([e for e in self._seen.values() if _is_gap(e, level)])

    def assert_no_gaps(self, level="L2", *, allow_no_calls=False):
        """Fail, naming the operations, if a judged call was not emulated at ``level``.

        Fails too when no call was recorded at all, which usually means the code under test
        is not talking to this instance or sandbox.
        """
        __tracebackhide__ = True
        found = self.gaps(level)
        if found:
            lines = "\n".join(f"  {g}" for g in found)
            raise AssertionError(
                f"MCLE did not emulate {len(found)} operation(s) at {level.upper()}:\n{lines}"
            )
        if not self._seen and not allow_no_calls:
            raise AssertionError(
                "MCLE recorded no calls here, so there is nothing to judge. Check that the code "
                "under test uses this instance (and, for a sandbox, its access key or the "
                f"{SANDBOX_HEADER} header), or pass allow_no_calls=True."
            )

    def sandbox(self):
        """A new isolated sandbox; use it as a context manager or call ``close()``."""
        made = self._call("POST", "sandboxes", body={})
        return Sandbox(self, made)


def _group(entries):
    counts = Counter(
        (e["cloud"], e["service"], e["op"], e["level"], e["status"]) for e in entries
    )
    return [Gap(*key, calls=n) for key, n in sorted(counts.items())]


class Sandbox(Client):
    """One sandbox of an instance.

    AWS clients using ``env``'s access key land in it. Other clouds' clients must send
    ``headers``; on an instance this process owns, their calls in the default sandbox made
    after this sandbox was created are read and judged as well.
    """

    def __init__(self, parent, made):
        super().__init__(parent.url, owned=parent.owned, ca_path=parent.ca_path)
        self.id = made["id"]
        self.access_key = made["access_key"]
        self.env = made["env"]
        self.headers = {SANDBOX_HEADER: self.id}
        self._scopes = [self.id] + ([DEFAULT_SANDBOX] if parent.owned else [])
        self._default_before = {e["request_id"] for e in self._entries(DEFAULT_SANDBOX)}
        if parent.owned:
            self._baseline = set(self._default_before)
        self._closed = False

    def assert_no_gaps(self, level="L2", *, allow_no_calls=False):
        __tracebackhide__ = True
        if not self.owned:
            stray = _group(
                [
                    e
                    for e in self._entries(DEFAULT_SANDBOX)
                    if e["request_id"] not in self._default_before and _is_gap(e, level.upper())
                ]
            )
            if stray:
                warnings.warn(
                    "gaps in the shared default sandbox, which may or may not be this test's: "
                    + "; ".join(map(str, stray)),
                    stacklevel=2,
                )
        super().assert_no_gaps(level, allow_no_calls=allow_no_calls)

    def sandbox(self):
        raise McleError("sandboxes do not nest; call sandbox() on the instance client")

    def close(self):
        if not self._closed:
            self._closed = True
            self._restore_faults()
            self._call("DELETE", f"sandboxes/{self.id}")

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()
