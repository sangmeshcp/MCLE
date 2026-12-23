# Messages built to exhaust the stack or the heap are refused and the process keeps serving.
# verifies(L2): gcp/logging: entries.write
# verifies(L2): gcp/firestore: projects.databases.documents.createDocument, projects.databases.documents.runQuery
import grpc
import pytest
import requests

DEPTH = 60_000


def varint(n):
    out = bytearray()
    while n > 0x7F:
        out.append(n & 0x7F | 0x80)
        n >>= 7
    out.append(n)
    return bytes(out)


def field(number, payload):
    return varint(number << 3 | 2) + varint(len(payload)) + payload


def nest(numbers, leaf=b"", depth=DEPTH):
    """`leaf` inside the length-delimited fields `numbers`, outermost first, repeated."""
    heads, size = [], len(leaf)
    for i in range(depth):
        head = varint(numbers[-1 - i % len(numbers)] << 3 | 2) + varint(size)
        heads.append(head)
        size += len(head)
    return b"".join(reversed(heads)) + leaf


def any_in_any(depth):
    url = field(1, b"type.googleapis.com/google.protobuf.Any")
    leaf = field(1, b"type.googleapis.com/google.protobuf.Struct")
    heads, size = [], len(leaf)
    for _ in range(depth):
        head = url + varint(2 << 3 | 2) + varint(size)
        heads.append(head)
        size += len(head)
    return b"".join(reversed(heads)) + leaf


def log_entry(entry):
    return field(1, b"projects/p/logs/l") + field(2, field(1, b"global")) + field(4, entry)


LOG = "google.logging.v2.LoggingServiceV2/WriteLogEntries"
CREATE = "google.firestore.v1.Firestore/CreateDocument"
QUERY = "google.firestore.v1.Firestore/RunQuery"
DOCUMENTS = b"projects/p/databases/(default)/documents"


def document(value):
    # Document.fields["a"] = value
    return field(1, DOCUMENTS) + field(2, b"c") + field(4, field(2, field(1, b"a") + field(2, value)))


# LogEntry.json_payload is a Struct (fields=1, entry value=2, struct_value=5, list_value=6);
# Firestore's Value has map_value=6 and array_value=9; a filter nests through composite_filter.
HOSTILE = {
    "struct": (LOG, lambda: log_entry(field(6, nest([1, 2, 5])))),
    "list-value": (LOG, lambda: log_entry(field(6, field(1, field(2, nest([6, 1])))))),
    "map-value": (CREATE, lambda: document(nest([6, 1, 2]))),
    "array-value": (CREATE, lambda: document(nest([9, 1]))),
    "structured-query": (QUERY, lambda: field(1, DOCUMENTS) + field(2, field(3, nest([1, 2])))),
    "unknown-groups": (LOG, lambda: varint(99 << 3 | 3) * DEPTH),
    "any-in-any": (LOG, lambda: log_entry(field(2, any_in_any(DEPTH)))),
    "length-past-the-end": (LOG, lambda: varint(4 << 3 | 2) + varint(1 << 62) + b"x"),
    "string-past-the-end": (LOG, lambda: varint(1 << 3 | 2) + varint(1 << 31) + b"x"),
}


def call(url, method, message):
    with grpc.insecure_channel(url.split("://")[1]) as channel:
        channel.unary_unary(f"/{method}")(message, timeout=30)


@pytest.mark.parametrize("case", HOSTILE)
def test_hostile_message_is_refused(mcle, case):
    method, message = HOSTILE[case]
    with pytest.raises(grpc.RpcError) as e:
        call(mcle, method, message())
    assert e.value.code() in (grpc.StatusCode.INTERNAL, grpc.StatusCode.INVALID_ARGUMENT), e.value.details()
    assert requests.get(f"{mcle}/_mcle/health", timeout=5).ok


def test_shallow_nesting_is_read(mcle):
    """The field numbers above are the real ones: the same shapes, nested to near the limit, are read."""
    call(mcle, LOG, log_entry(field(6, nest([1, 2, 5], depth=84))))
    call(mcle, CREATE, document(nest([6, 1, 2], depth=9)))
    call(mcle, LOG, log_entry(field(2, any_in_any(96))))


@pytest.mark.parametrize("prefix", [b"\x00\xff\xff\xff\xff", b"\x00\x00\x10\x00\x00"],
                         ids=["past-the-limit", "past-the-end"])
def test_frame_longer_than_its_message_is_refused(mcle, prefix):
    r = requests.post(f"{mcle}/{LOG}", data=prefix + b"x", headers={"content-type": "application/grpc"}, timeout=10)
    assert r.headers["grpc-status"] in ("8", "13"), r.headers
    assert requests.get(f"{mcle}/_mcle/health", timeout=5).ok
