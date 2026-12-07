# verifies(L2): oci/nosql: CreateTable, ListTables, GetTable, UpdateTable, DeleteTable, ChangeTableCompartment, ListTableUsage
# verifies(L2): oci/nosql: CreateIndex, ListIndexes, GetIndex, DeleteIndex, GetWorkRequest, ListWorkRequests, ListWorkRequestErrors, ListWorkRequestLogs, DeleteWorkRequest
# verifies(L2): oci/nosql: UpdateRow, GetRow, DeleteRow, Query, PrepareStatement, SummarizeStatement
import uuid

import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
M = oci.nosql.models


@pytest.fixture
def nosql(mcle, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    cfg = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
           "fingerprint": FINGERPRINT, "key_file": str(key_file)}
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], FINGERPRINT, str(key_file))
    return oci.nosql.NosqlClient(cfg, signer=signer, service_endpoint=mcle)


@pytest.fixture
def comp():
    return "ocid1.compartment.oc1.." + uuid.uuid4().hex[:8]


def make(nosql, comp, ddl, name):
    r = nosql.create_table(M.CreateTableDetails(
        name=name, compartment_id=comp, ddl_statement=ddl,
        table_limits=M.TableLimits(max_read_units=10, max_write_units=10, max_storage_in_g_bs=1)))
    assert r.status == 202
    wr = nosql.get_work_request(r.headers["opc-work-request-id"]).data
    assert wr.status == "SUCCEEDED" and wr.operation_type == "CREATE_TABLE"
    return nosql.get_table(name, compartment_id=comp).data


USERS = ("CREATE TABLE users (id INTEGER, region STRING, name STRING NOT NULL DEFAULT 'anon', "
         "age INTEGER, info JSON, PRIMARY KEY(SHARD(region), id)) USING TTL 30 DAYS")


def test_tables_and_indexes(nosql, comp):
    t = make(nosql, comp, USERS, "users")
    assert t.lifecycle_state == "ACTIVE" and t.schema.primary_key == ["region", "id"]
    assert t.schema.shard_key == ["region"] and t.schema.ttl == 30
    assert [c.name for c in t.schema.columns] == ["id", "region", "name", "age", "info"]
    with pytest.raises(oci.exceptions.ServiceError) as e:
        make(nosql, comp, USERS, "users")
    assert e.value.status == 409
    with pytest.raises(oci.exceptions.ServiceError) as e:
        nosql.create_table(M.CreateTableDetails(name="bad", compartment_id=comp, ddl_statement="CREATE TABLE bad (x)"))
    assert e.value.status == 400

    assert [x.name for x in nosql.list_tables(comp).data.items] == ["users"]
    assert nosql.get_table(t.id).data.name == "users"

    nosql.update_table("users", M.UpdateTableDetails(compartment_id=comp,
                                                     ddl_statement="ALTER TABLE users (ADD email STRING)"))
    assert [c.name for c in nosql.get_table(t.id).data.schema.columns][-1] == "email"
    nosql.update_table(t.id, M.UpdateTableDetails(table_limits=M.TableLimits(
        max_read_units=20, max_write_units=20, max_storage_in_g_bs=2)))
    assert nosql.get_table(t.id).data.table_limits.max_read_units == 20

    r = nosql.create_index(t.id, M.CreateIndexDetails(name="by_age", keys=[M.IndexKey(column_name="age")]))
    assert nosql.get_work_request(r.headers["opc-work-request-id"]).data.operation_type == "UPDATE_TABLE"
    assert [i.name for i in nosql.list_indexes(t.id).data.items] == ["by_age"]
    assert nosql.get_index(t.id, "by_age").data.keys[0].column_name == "age"
    with pytest.raises(oci.exceptions.ServiceError) as e:
        nosql.create_index(t.id, M.CreateIndexDetails(name="by_age", keys=[M.IndexKey(column_name="age")]))
    assert e.value.status == 409
    nosql.delete_index(t.id, "by_age")
    assert nosql.list_indexes(t.id).data.items == []
    assert nosql.list_table_usage(t.id).data.items == []

    other = comp + "x"
    nosql.change_table_compartment(t.id, M.ChangeTableCompartmentDetails(to_compartment_id=other))
    assert nosql.get_table(t.id).data.compartment_id == other

    r = nosql.delete_table(t.id)
    wr = r.headers["opc-work-request-id"]
    assert nosql.list_work_request_errors(wr).data.items == []
    assert nosql.list_work_request_logs(wr).data.items == []
    assert nosql.list_work_requests(comp).data.items == []
    nosql.delete_work_request(wr)
    with pytest.raises(oci.exceptions.ServiceError) as e:
        nosql.get_table(t.id)
    assert e.value.status == 404


def test_rows(nosql, comp):
    t = make(nosql, comp, USERS, "users")
    r = nosql.update_row(t.id, M.UpdateRowDetails(value={"id": 1, "region": "eu", "age": 30,
                                                          "info": {"city": "Oslo"}})).data
    assert r.version
    got = nosql.get_row(t.id, ["region:eu", "id:1"]).data
    assert got.value == {"id": 1, "region": "eu", "name": "anon", "age": 30, "info": {"city": "Oslo"}}
    assert got.time_of_expiration is not None
    assert nosql.get_row("users", ["region:eu", "id:2"], compartment_id=comp).data.value is None

    dup = nosql.update_row(t.id, M.UpdateRowDetails(value={"id": 1, "region": "eu"}, option="IF_ABSENT",
                                                    is_get_return_row=True)).data
    assert dup.version is None and dup.existing_value["age"] == 30
    assert nosql.update_row(t.id, M.UpdateRowDetails(value={"id": 9, "region": "eu"},
                                                     option="IF_PRESENT")).data.version is None
    stale = nosql.update_row(t.id, M.UpdateRowDetails(value={"id": 1, "region": "eu", "age": 31}),
                             if_match="bm90LWEtdmVyc2lvbg==").data
    assert stale.version is None
    nosql.update_row(t.id, M.UpdateRowDetails(value={"id": 1, "region": "eu", "age": 31}), if_match=r.version)
    assert nosql.get_row(t.id, ["region:eu", "id:1"]).data.value["age"] == 31

    with pytest.raises(oci.exceptions.ServiceError) as e:
        nosql.update_row(t.id, M.UpdateRowDetails(value={"id": "x", "region": "eu"}))
    assert e.value.status == 400
    with pytest.raises(oci.exceptions.ServiceError) as e:
        nosql.get_row(t.id, ["id:1"])
    assert e.value.status == 400

    assert nosql.delete_row(t.id, ["region:eu", "id:1"]).data.is_success
    assert not nosql.delete_row(t.id, ["region:eu", "id:1"]).data.is_success


def test_queries(nosql, comp):
    t = make(nosql, comp, USERS, "users")
    cities = ["Oslo", "Rome", "Lima"]
    for i in range(9):
        nosql.update_row(t.id, M.UpdateRowDetails(value={
            "id": i, "region": "eu" if i % 2 == 0 else "us", "name": f"u{i}", "age": 20 + i,
            "info": {"city": cities[i % 3], "tags": [f"t{i % 2}"]}}))

    def q(stmt, **kw):
        return nosql.query(M.QueryDetails(compartment_id=comp, statement=stmt, **kw)).data.items

    rows = q("SELECT id, u.info.city AS city FROM users u WHERE u.age >= 25 AND u.info.city IN ('Oslo', 'Lima') "
             "ORDER BY id DESC LIMIT 3")
    assert rows == [{"id": 8, "city": "Lima"}, {"id": 6, "city": "Oslo"}, {"id": 5, "city": "Lima"}]
    assert q("SELECT count(*) AS n, sum(age) AS s, avg(age) FROM users WHERE region = 'eu'") == \
        [{"n": 5, "s": 120, "Column_3": 24.0}]
    grouped = q("SELECT region, count(*) AS n FROM users GROUP BY region")
    assert sorted((g["region"], g["n"]) for g in grouped) == [("eu", 5), ("us", 4)]
    assert q("DECLARE $min INTEGER; SELECT id FROM users WHERE age > $min ORDER BY id",
             variables={"$min": 26}) == [{"id": 7}, {"id": 8}]

    prepared = nosql.prepare_statement(comp, "SELECT name FROM users WHERE id = $id").data.statement
    assert q(prepared, is_prepared=True, variables={"$id": 3}) == [{"name": "u3"}]
    summary = nosql.summarize_statement(comp, "SELECT * FROM users").data
    assert summary.operation == "SELECT" and summary.table_name == "users"
    assert nosql.summarize_statement(comp, "SELEC * FROM users").data.syntax_error

    pages = oci.pagination.list_call_get_all_results(
        nosql.query, M.QueryDetails(compartment_id=comp, statement="SELECT * FROM users"), limit=4).data
    assert len(pages) == 9

    assert q("INSERT INTO users (id, region, name) VALUES (100, 'ap', 'new')") == [{"NumRowsInserted": 1}]
    assert q("INSERT INTO users (id, region, name) VALUES (100, 'ap', 'again')") == [{"NumRowsInserted": 0}]
    assert q("UPSERT INTO users (id, region, name) VALUES (100, 'ap', 'again')") == [{"NumRowsInserted": 1}]
    assert q("UPDATE users u SET u.age = 99, u.info = {'city': 'Kyiv'} WHERE id = 100") == [{"NumRowsUpdated": 1}]
    row = nosql.get_row(t.id, ["region:ap", "id:100"]).data.value
    assert row["age"] == 99 and row["info"] == {"city": "Kyiv"} and row["name"] == "again"
    assert q("DELETE FROM users WHERE age < 23") == [{"numRowsDeleted": 3}]
    assert q("SELECT count(*) FROM users") == [{"Column_1": 7}]

    with pytest.raises(oci.exceptions.ServiceError) as e:
        q("SELECT * FROM nope")
    assert e.value.status == 404
    with pytest.raises(oci.exceptions.ServiceError) as e:
        q("SELECT * FROM users WHERE")
    assert e.value.status == 400
