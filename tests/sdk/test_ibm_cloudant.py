# verifies(L2): ibm/cloudant: get_server_information, get_uuids, get_all_dbs, post_dbs_info, put_database, get_database_information, head_database, delete_database
# verifies(L2): ibm/cloudant: post_document, put_document, get_document, head_document, delete_document, post_all_docs, post_bulk_docs, post_bulk_get
# verifies(L2): ibm/cloudant: post_find, post_explain, post_index, get_indexes_information, delete_index, post_changes
# verifies(L2): ibm/cloudant: get_all_docs, get_changes
import uuid

import pytest
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibmcloudant.cloudant_v1 import BulkDocs, BulkGetQueryDocument, CloudantV1, Document, IndexDefinition, IndexField


@pytest.fixture
def cl(mcle):
    c = CloudantV1(authenticator=IAMAuthenticator("any-api-key", url=mcle))
    c.set_service_url(mcle)
    c.set_default_headers({"Host": "acct-bluemix.cloudantnosqldb.appdomain.cloud"})
    return c


@pytest.fixture
def db(cl):
    name = "db" + uuid.uuid4().hex[:8]
    cl.put_database(db=name)
    return name


def _status(fn):
    with pytest.raises(ApiException) as e:
        fn()
    return e.value.status_code


def test_databases(cl):
    assert cl.get_server_information().get_result()["vendor"]["name"] == "IBM Cloudant"
    assert len(cl.get_uuids(count=3).get_result()["uuids"]) == 3
    name = "db" + uuid.uuid4().hex[:8]
    assert cl.put_database(db=name).get_result() == {"ok": True}
    assert _status(lambda: cl.put_database(db=name)) == 412
    assert _status(lambda: cl.put_database(db="Bad")) == 400
    assert name in cl.get_all_dbs().get_result()
    info = cl.get_database_information(db=name).get_result()
    assert info["db_name"] == name and info["doc_count"] == 0
    assert cl.head_database(db=name).get_status_code() == 200
    dbs = cl.post_dbs_info(keys=[name, "nope"]).get_result()
    assert dbs[0]["info"]["db_name"] == name and dbs[1]["error"] == "not_found"
    cl.delete_database(db=name)
    assert _status(lambda: cl.get_database_information(db=name)) == 404


def test_documents(cl, db):
    r = cl.put_document(db=db, doc_id="a", document=Document(name="Ada", n=1)).get_result()
    assert r["ok"] and r["rev"].startswith("1-")
    assert _status(lambda: cl.put_document(db=db, doc_id="a", document=Document(n=2))) == 409
    r2 = cl.put_document(db=db, doc_id="a", document=Document(_rev=r["rev"], name="Ada", n=2)).get_result()
    assert r2["rev"].startswith("2-")
    got = cl.get_document(db=db, doc_id="a").get_result()
    assert got["n"] == 2 and got["_rev"] == r2["rev"]
    assert cl.head_document(db=db, doc_id="a").get_headers()["ETag"].strip('"') == r2["rev"]
    auto = cl.post_document(db=db, document=Document(kind="auto")).get_result()
    assert len(auto["id"]) == 32
    cl.delete_document(db=db, doc_id=auto["id"], rev=auto["rev"])

    assert _status(lambda: cl.delete_document(db=db, doc_id="a", rev=r["rev"])) == 409
    cl.delete_document(db=db, doc_id="a", rev=r2["rev"])
    assert _status(lambda: cl.get_document(db=db, doc_id="a")) == 404
    again = cl.put_document(db=db, doc_id="a", document=Document(n=3)).get_result()
    assert again["rev"].startswith("4-")

    bulk = cl.post_bulk_docs(db=db, bulk_docs=BulkDocs(docs=[
        Document(_id="b", n=5), Document(_id="a", n=9), Document(_id="c", n=6)])).get_result()
    assert [x.get("error") for x in bulk] == [None, "conflict", None]
    rows = cl.post_all_docs(db=db, include_docs=True, start_key="b").get_result()
    assert [x["id"] for x in rows["rows"]] == ["b", "c"] and rows["rows"][0]["doc"]["n"] == 5
    assert rows["total_rows"] == 3
    keyed = cl.post_all_docs(db=db, keys=["a", "zz"]).get_result()["rows"]
    assert keyed[0]["value"]["rev"] == again["rev"] and keyed[1]["error"] == "not_found"
    got = cl.post_bulk_get(db=db, docs=[BulkGetQueryDocument(id="b"), BulkGetQueryDocument(id="nope")]).get_result()
    assert got["results"][0]["docs"][0]["ok"]["n"] == 5 and "error" in got["results"][1]["docs"][0]

    ch = cl.post_changes(db=db, include_docs=True).get_result()
    assert {c["id"] for c in ch["results"]} == {"a", "b", "c", auto["id"]}
    since = cl.post_changes(db=db, since=ch["last_seq"]).get_result()
    assert since["results"] == []
    cl.put_document(db=db, doc_id="d", document=Document(n=7))
    assert [c["id"] for c in cl.post_changes(db=db, since=ch["last_seq"]).get_result()["results"]] == ["d"]

    # The GET forms take JSON-encoded query parameters.
    def get(path, **params):
        return cl.send(cl.prepare_request(method="GET", url=f"/{db}/{path}", headers={}, params=params)).get_result()
    assert [r["id"] for r in get("_all_docs", startkey='"c"', limit=2)["rows"]] == ["c", "d"]
    assert [c["id"] for c in get("_changes", since=ch["last_seq"])["results"]] == ["d"]


def test_find_and_indexes(cl, db):
    cities = ["Oslo", "Rome", "Lima"]
    cl.post_bulk_docs(db=db, bulk_docs=BulkDocs(docs=[
        Document(_id=f"i{i}", n=i, city=cities[i % 3], tags=[f"t{i % 2}"], meta={"even": i % 2 == 0})
        for i in range(9)]))

    res = cl.post_find(db=db, selector={"n": {"$gte": 6}}, fields=["_id", "n"]).get_result()
    assert sorted(d["n"] for d in res["docs"]) == [6, 7, 8] and set(res["docs"][0]) == {"_id", "n"}
    assert "warning" in res
    sel = {"$and": [{"city": {"$in": ["Oslo", "Lima"]}}, {"meta.even": True}, {"tags": {"$elemMatch": {"$eq": "t0"}}}]}
    assert sorted(d["_id"] for d in cl.post_find(db=db, selector=sel).get_result()["docs"]) == ["i0", "i2", "i6", "i8"]
    assert [d["_id"] for d in cl.post_find(db=db, selector={"city": {"$regex": "^R"}}).get_result()["docs"]] == ["i1", "i4", "i7"]

    assert _status(lambda: cl.post_find(db=db, selector={"n": {"$gt": 0}}, sort=[{"n": "desc"}])) == 400
    idx = cl.post_index(db=db, index=IndexDefinition(fields=[IndexField(n="asc")]), name="by-n", ddoc="nidx").get_result()
    assert idx["result"] == "created" and idx["id"] == "_design/nidx"
    assert cl.post_index(db=db, index=IndexDefinition(fields=[IndexField(n="asc")]), name="by-n",
                         ddoc="nidx").get_result()["result"] == "exists"
    names = [i["name"] for i in cl.get_indexes_information(db=db).get_result()["indexes"]]
    assert names == ["_all_docs", "by-n"]

    page = cl.post_find(db=db, selector={"n": {"$gt": 0}}, sort=[{"n": "desc"}], limit=3).get_result()
    assert [d["n"] for d in page["docs"]] == [8, 7, 6]
    nxt = cl.post_find(db=db, selector={"n": {"$gt": 0}}, sort=[{"n": "desc"}], limit=3,
                       bookmark=page["bookmark"]).get_result()
    assert [d["n"] for d in nxt["docs"]] == [5, 4, 3]
    assert cl.post_explain(db=db, selector={"n": {"$gt": 0}}, sort=[{"n": "asc"}]).get_result()["index"]["name"] == "by-n"

    cl.delete_index(db=db, ddoc="nidx", type="json", index="by-n")
    assert _status(lambda: cl.delete_index(db=db, ddoc="nidx", type="json", index="by-n")) == 404
