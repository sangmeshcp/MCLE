# verifies(L2): ibm/cloudant: get_design_document, head_design_document, put_design_document, delete_design_document, post_design_docs
# verifies(L2): ibm/cloudant: get_attachment, head_attachment, put_attachment, delete_attachment
# verifies(L2): ibm/cloudant: get_local_document, head_local_document, put_local_document, delete_local_document
# verifies(L2): ibm/cloudant: get_security, put_security, post_all_docs_queries, post_revs_diff, get_up_information, head_up_information
# verifies(L2): ibm/cloudant: get_partition_information, post_partition_all_docs, post_partition_find, post_partition_explain
import base64
import uuid

from ibmcloudant.cloudant_v1 import AllDocsQuery, Attachment, CloudantV1, DesignDocument, Document

from test_ibm_cloudant import _status, cl, db  # noqa: F401  (fixtures)
from test_ibm_users_roles import client, enforcing, status, world  # noqa: F401  (fixture)


def test_design_local_and_attachments(cl, db):  # noqa: F811
    assert cl.get_up_information().get_result()["status"] == "ok"
    assert cl.head_up_information().get_status_code() == 200
    made = cl.put_design_document(db=db, ddoc="app", design_document=DesignDocument(
        language="query")).get_result()
    assert made["id"] == "_design/app"
    assert cl.get_design_document(db=db, ddoc="app").get_result()["language"] == "query"
    assert cl.head_design_document(db=db, ddoc="app").get_status_code() == 200
    assert [r["id"] for r in cl.post_design_docs(db=db).get_result()["rows"]] == ["_design/app"]
    cl.delete_design_document(db=db, ddoc="app", rev=made["rev"])
    assert _status(lambda: cl.get_design_document(db=db, ddoc="app")) == 404

    cl.put_local_document(db=db, doc_id="checkpoint", document=Document(seq="5"))
    assert cl.get_local_document(db=db, doc_id="checkpoint").get_result()["seq"] == "5"
    assert cl.head_local_document(db=db, doc_id="checkpoint").get_status_code() == 200
    assert cl.get_database_information(db=db).get_result()["doc_count"] == 0
    cl.delete_local_document(db=db, doc_id="checkpoint")
    assert _status(lambda: cl.get_local_document(db=db, doc_id="checkpoint")) == 404

    rev = cl.put_attachment(db=db, doc_id="a", attachment_name="note.txt", attachment=b"hello",
                            content_type="text/plain").get_result()["rev"]
    got = cl.get_attachment(db=db, doc_id="a", attachment_name="note.txt").get_result()
    assert got.content == b"hello"
    assert cl.head_attachment(db=db, doc_id="a", attachment_name="note.txt").get_status_code() == 200
    doc = cl.get_document(db=db, doc_id="a").get_result()
    assert doc["_attachments"]["note.txt"]["stub"] and doc["_attachments"]["note.txt"]["length"] == 5
    # A stub keeps the attachment through an update; inline data adds another.
    doc["n"] = 1
    doc["_attachments"]["more"] = {"content_type": "text/plain", "data": base64.b64encode(b"x").decode()}
    rev = cl.put_document(db=db, doc_id="a", document=Document.from_dict(doc)).get_result()["rev"]
    assert set(cl.get_document(db=db, doc_id="a").get_result()["_attachments"]) == {"note.txt", "more"}
    assert _status(lambda: cl.delete_attachment(db=db, doc_id="a", attachment_name="more", rev="1-x")) == 409
    cl.delete_attachment(db=db, doc_id="a", attachment_name="more", rev=rev)
    assert _status(lambda: cl.get_attachment(db=db, doc_id="a", attachment_name="more")) == 404

    diff = cl.post_revs_diff(db=db, document_revisions={"a": ["9-z"], "b": ["1-y"]}).get_result()
    assert diff == {"a": {"missing": ["9-z"]}, "b": {"missing": ["1-y"]}}
    cl.put_security(db=db, members={"names": ["someone"]})
    assert cl.get_security(db=db).get_result()["members"]["names"] == ["someone"]
    both = cl.post_all_docs_queries(db=db, queries=[AllDocsQuery(), AllDocsQuery(limit=0)]).get_result()
    assert [len(r["rows"]) for r in both["results"]] == [1, 0]
    assert Attachment  # the SDK model the stubs deserialize into


def test_partitions(cl):  # noqa: F811
    name = "p" + uuid.uuid4().hex[:8]
    cl.put_database(db=name, partitioned=True)
    assert _status(lambda: cl.put_document(db=name, doc_id="plain", document=Document(n=1))) == 400
    for i, part in enumerate(["a", "a", "b"]):
        cl.put_document(db=name, doc_id=f"{part}:{i}", document=Document(n=i))
    assert cl.get_partition_information(db=name, partition_key="a").get_result()["doc_count"] == 2
    rows = cl.post_partition_all_docs(db=name, partition_key="a").get_result()["rows"]
    assert [r["id"] for r in rows] == ["a:0", "a:1"]
    found = cl.post_partition_find(db=name, partition_key="b", selector={"n": {"$gte": 0}}).get_result()
    assert [d["_id"] for d in found["docs"]] == ["b:2"]
    assert cl.post_partition_explain(db=name, partition_key="b",
                                     selector={"n": 2}).get_result()["dbname"] == name
    other = "o" + uuid.uuid4().hex[:8]
    cl.put_database(db=other)
    assert _status(lambda: cl.get_partition_information(db=other, partition_key="a")) == 400


def test_security_needs_permission(world):  # noqa: F811
    def cloudant(headers):
        return client(CloudantV1, world, "acct-bluemix.cloudantnosqldb.appdomain.cloud", headers)

    admin = cloudant(world.admin)
    admin.put_database(db="guarded")
    admin.put_security(db="guarded", members={})
    with enforcing(world.url):
        assert status(cloudant(world.user).put_security, db="guarded", members={}) == 403
