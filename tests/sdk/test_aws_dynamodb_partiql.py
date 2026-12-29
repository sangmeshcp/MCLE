# verifies(L2): aws/dynamodb: ExecuteStatement, BatchExecuteStatement, ExecuteTransaction
import json

import pytest
from botocore.exceptions import ClientError

from conftest import start
from test_aws_cloudformation import client, code


def table(ddb, name):
    ddb.create_table(
        TableName=name, BillingMode="PAY_PER_REQUEST",
        KeySchema=[{"AttributeName": "k", "KeyType": "HASH"}, {"AttributeName": "s", "KeyType": "RANGE"}],
        AttributeDefinitions=[{"AttributeName": "k", "AttributeType": "S"},
                              {"AttributeName": "s", "AttributeType": "N"}])


def test_statements(sandbox):
    url, sb = sandbox
    ddb = client(url, "dynamodb", sb["access_key"])
    table(ddb, "t")

    def run(statement, *params, **kw):
        if params:
            kw["Parameters"] = list(params)
        return ddb.execute_statement(Statement=statement, **kw)

    for s in range(1, 4):
        run('INSERT INTO "t" VALUE {\'k\': \'a\', \'s\': ?, \'name\': \'it\'\'s\', \'tags\': <<\'x\', \'y\'>>, '
            '\'m\': {\'n\': [1, true, null]}}', {"N": str(s)})
    with pytest.raises(ClientError) as e:
        run("INSERT INTO t VALUE {'k': 'a', 's': 1}")
    assert code(e) == "DuplicateItemException"

    items = run('SELECT * FROM "t" WHERE k = ? AND s >= 2 ORDER BY s DESC', {"S": "a"})["Items"]
    assert [i["s"]["N"] for i in items] == ["3", "2"]
    assert items[0]["name"] == {"S": "it's"} and items[0]["m"]["M"]["n"]["L"][1] == {"BOOL": True}
    assert run("SELECT s, m.n[0] FROM t WHERE s IN [1, 9] OR begins_with(name, 'zz')")["Items"] == [
        {"s": {"N": "1"}, "m": {"M": {"n": {"L": [{"N": "1"}]}}}}]
    assert len(run("SELECT * FROM t WHERE k = 'a' AND s > 1 AND s < 3")["Items"]) == 1

    page = run("SELECT * FROM t WHERE k = 'a'", Limit=2)
    assert len(page["Items"]) == 2
    assert len(run("SELECT * FROM t WHERE k = 'a'", NextToken=page["NextToken"])["Items"]) == 1

    new = run("UPDATE t SET total = 5 SET \"name\" = ? REMOVE tags WHERE k = 'a' AND s = 1 RETURNING ALL NEW *",
              {"S": "n"})["Items"][0]
    assert new["total"] == {"N": "5"} and new["name"] == {"S": "n"} and "tags" not in new
    run("UPDATE t SET total = total + 2 WHERE k = 'a' AND s = 1")
    assert run("SELECT total FROM t WHERE k = 'a' AND s = 1")["Items"] == [{"total": {"N": "7"}}]
    for statement in ["UPDATE t SET total = 1 WHERE k = 'a' AND s = 99",
                      "DELETE FROM t WHERE k = 'a' AND s = 1 AND total = 0"]:
        with pytest.raises(ClientError) as e:
            run(statement)
        assert code(e) == "ConditionalCheckFailedException"
    for statement in ["DELETE FROM t WHERE k = 'a'", "SELECT FROM t", "DROP TABLE t",
                      "SELECT * FROM t WHERE k = ?"]:
        with pytest.raises(ClientError) as e:
            run(statement)
        assert code(e) == "ValidationException", statement

    got = ddb.batch_execute_statement(Statements=[
        {"Statement": "SELECT * FROM t WHERE k = 'a' AND s = 2"},
        {"Statement": "SELECT * FROM t WHERE k = 'a' AND s = 42"},
        {"Statement": "SELECT * FROM t WHERE k = 'a'"}])["Responses"]
    assert got[0]["Item"]["s"] == {"N": "2"} and "Item" not in got[1]
    assert got[2]["Error"]["Code"] == "ValidationError"

    with pytest.raises(ClientError) as e:
        ddb.execute_transaction(TransactStatements=[
            {"Statement": "INSERT INTO t VALUE {'k': 'b', 's': 1}"},
            {"Statement": "INSERT INTO t VALUE {'k': 'a', 's': 2}"}])
    assert code(e) == "TransactionCanceledException"
    ddb.execute_transaction(TransactStatements=[
        {"Statement": "INSERT INTO t VALUE {'k': 'b', 's': 1}"},
        {"Statement": "DELETE FROM t WHERE k = 'a' AND s = 2"}])
    reads = ddb.execute_transaction(TransactStatements=[
        {"Statement": "SELECT * FROM t WHERE k = 'b' AND s = 1"}])["Responses"]
    assert reads[0]["Item"]["k"] == {"S": "b"}
    assert ddb.scan(TableName="t")["Count"] == 3


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_iam_judges_the_verb_and_table(enforcing):
    admin = client(enforcing, "dynamodb")
    table(admin, "mine")
    table(admin, "theirs")
    iam = client(enforcing, "iam")
    iam.create_user(UserName="u")
    key = iam.create_access_key(UserName="u")["AccessKey"]
    iam.put_user_policy(UserName="u", PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [
            {"Effect": "Allow", "Action": "dynamodb:PartiQLSelect",
             "Resource": "arn:aws:dynamodb:us-east-1:000000000000:table/mine"}]}))
    user = client(enforcing, "dynamodb", key["AccessKeyId"], key["SecretAccessKey"])
    assert user.execute_statement(Statement="SELECT * FROM mine")["Items"] == []
    for statement in ["SELECT * FROM theirs", "INSERT INTO mine VALUE {'k': 'a', 's': 1}"]:
        with pytest.raises(ClientError) as e:
            user.execute_statement(Statement=statement)
        assert code(e) == "AccessDeniedException"
    with pytest.raises(ClientError) as e:
        user.batch_execute_statement(Statements=[{"Statement": "SELECT * FROM mine WHERE k='a' AND s=1"},
                                                 {"Statement": "SELECT * FROM theirs WHERE k='a' AND s=1"}])
    assert code(e) == "AccessDeniedException"
