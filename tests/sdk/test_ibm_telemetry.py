# verifies(L2): ibm/logs: IngestSingles, Query
# verifies(L2): ibm/monitoring: RemoteWrite, QueryGet, QueryPost, QueryRangeGet, QueryRangePost, Labels, LabelValues, Series
import json
import struct
import time

import requests

H = {"Authorization": "Bearer e30.eyJzdWIiOiJ0ZXN0In0."}


def sse(text):
    return [json.loads(line[5:]) for line in text.splitlines() if line.startswith("data:")]


def test_logs_ingest_and_query(mcle):
    now = time.time()
    entries = [
        {"applicationName": "shop", "subsystemName": "api", "severity": 3,
         "text": "GET /cart 200", "timestamp": (now - 5) * 1000},
        {"applicationName": "shop", "subsystemName": "api", "severity": 5,
         "text": json.dumps({"msg": "payment failed", "code": 502}), "timestamp": (now - 3) * 1000},
        {"applicationName": "shop", "subsystemName": "worker", "severity": 3,
         "text": "job done", "timestamp": (now - 1) * 1000},
    ]
    r = requests.post(f"{mcle}/logs/v1/singles", json=entries, headers=H)
    assert r.status_code == 200, r.text

    def query(q, syntax):
        r = requests.post(f"{mcle}/v1/query", headers={**H, "Accept": "text/event-stream"},
                          json={"query": q, "metadata": {"syntax": syntax, "limit": 100}})
        assert r.status_code == 200, r.text
        assert r.headers["content-type"].startswith("text/event-stream")
        events = sse(r.text)
        assert "query_id" in events[0]
        return [row for e in events[1:] for row in e["result"]["results"]]

    rows = query("source logs | filter $l.subsystemname == 'api' && $m.severity == ERROR", "dataprime")
    assert len(rows) == 1
    assert json.loads(rows[0]["user_data"])["code"] == 502
    labels = {x["key"]: x["value"] for x in rows[0]["labels"]}
    assert labels["applicationname"] == "shop"

    rows = query("applicationname:shop AND NOT subsystemname:worker", "lucene")
    assert len(rows) == 2

    r = requests.post(f"{mcle}/v1/query", headers=H, json={"query": "source logs | bogus", "metadata": {"syntax": "dataprime"}})
    assert r.status_code == 400


def _varint(n):
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def _field(num, data):
    return _varint(num << 3 | 2) + _varint(len(data)) + data


def _write_request(series):
    out = b""
    for labels, samples in series:
        ts = b"".join(_field(1, _field(1, k.encode()) + _field(2, v.encode())) for k, v in sorted(labels.items()))
        ts += b"".join(_field(2, b"\x09" + struct.pack("<d", v) + b"\x10" + _varint(t)) for t, v in samples)
        out += _field(1, ts)
    return out


def _snappy(data):
    out = _varint(len(data))
    for i in range(0, len(data), 60):
        chunk = data[i:i + 60]
        out += bytes([(len(chunk) - 1) << 2]) + chunk
    return out


def test_monitoring_remote_write_and_promql(mcle):
    now_ms = int(time.time() * 1000) // 1000 * 1000
    t0 = now_ms - 60_000
    series = [
        ({"__name__": "http_requests_total", "job": "api", "code": "200"}, [(t0, 0), (t0 + 30_000, 30), (t0 + 60_000, 60)]),
        ({"__name__": "http_requests_total", "job": "api", "code": "500"}, [(t0, 0), (t0 + 60_000, 6)]),
        ({"__name__": "queue_depth", "job": "worker"}, [(t0 + 60_000, 7)]),
    ]
    body = _snappy(_write_request(series))
    r = requests.post(f"{mcle}/prometheus/remote/write", data=body, headers={
        **H, "Content-Type": "application/x-protobuf", "Content-Encoding": "snappy",
        "X-Prometheus-Remote-Write-Version": "0.1.0"})
    assert r.status_code == 204, r.text

    api = f"{mcle}/prometheus/api/v1"
    t = now_ms / 1000
    r = requests.get(f"{api}/query", headers=H, params={"query": 'http_requests_total{code=~"2.."}', "time": t})
    data = r.json()["data"]
    assert data["resultType"] == "vector"
    assert [(x["metric"]["code"], x["value"][1]) for x in data["result"]] == [("200", "60")]

    r = requests.post(f"{api}/query", headers=H,
                      data={"query": "sum by (job) (increase(http_requests_total[2m]))", "time": t})
    assert [(x["metric"], x["value"][1]) for x in r.json()["data"]["result"]] == [({"job": "api"}, "66")]

    r = requests.post(f"{api}/query", headers=H, data={"query": "queue_depth > 5", "time": t})
    assert r.json()["data"]["result"][0]["metric"]["__name__"] == "queue_depth"

    r = requests.get(f"{api}/query_range", headers=H, params={
        "query": 'http_requests_total{code="200"}', "start": (t0 + 30_000) / 1000, "end": t, "step": "15s"})
    values = r.json()["data"]["result"][0]["values"]
    assert [v for _, v in values] == ["30", "30", "60"]

    r = requests.post(f"{api}/query_range", headers=H, data={"query": "1 + 1", "start": t - 30, "end": t, "step": 30})
    assert r.json()["data"]["result"][0]["values"] == [[t - 30, "2"], [t, "2"]]

    r = requests.get(f"{api}/labels", headers=H)
    assert {"__name__", "code", "job"} <= set(r.json()["data"])
    r = requests.get(f"{api}/label/job/values", headers=H)
    assert r.json()["data"] == ["api", "worker"]
    r = requests.get(f"{api}/series", headers=H, params={"match[]": "queue_depth"})
    assert r.json()["data"] == [{"__name__": "queue_depth", "job": "worker"}]

    r = requests.get(f"{api}/query", headers=H, params={"query": "rate(http_requests_total)"})
    assert r.status_code == 400
    assert r.json()["errorType"] == "bad_data"
