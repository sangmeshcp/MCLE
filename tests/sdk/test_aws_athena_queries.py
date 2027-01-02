# verifies(L2): aws/athena: StartQueryExecution, GetQueryExecution, GetQueryResults, ListQueryExecutions, StopQueryExecution, BatchGetQueryExecution
"""Athena queries over the stand-in container CLI, which answers as Trino's statement protocol
does. No real Trino image runs."""
import pytest
from botocore.exceptions import ClientError

from compute_fake import emulator, linux, until
from test_aws_iam_resources import client

ON = {"MCLE_ATHENA_QUERIES": "trino", "MCLE_TRINO_IMAGE": "trino-fake"}


def code(error):
    return error.value.response["Error"]["Code"]


def finished(a, query):
    def done():
        found = a.get_query_execution(QueryExecutionId=query)["QueryExecution"]
        return found if found["Status"]["State"] not in ("QUEUED", "RUNNING") else None
    return until(done, f"query {query}")


@linux
def test_off_by_default(tmp_path):
    for engine in emulator(tmp_path, {"MCLE_TRINO_IMAGE": "trino-fake"}):
        a = client(engine.url, "athena")
        with pytest.raises(ClientError) as e:
            a.start_query_execution(QueryString="SELECT 1",
                                    ResultConfiguration={"OutputLocation": "s3://b/"})
        assert code(e) == "NotImplementedException"
        assert not engine.commands("run ")


@linux
def test_queries(tmp_path):
    for engine in emulator(tmp_path, ON):
        s3 = client(engine.url, "s3")
        s3.create_bucket(Bucket="athena-out")
        a = client(engine.url, "athena")
        with pytest.raises(ClientError) as e:
            a.start_query_execution(QueryString="SELECT 1")
        assert code(e) == "InvalidRequestException"
        output = {"OutputLocation": "s3://athena-out/r/"}
        query = a.start_query_execution(QueryString="SELECT n, s FROM t", ClientRequestToken="t" * 32,
                                        QueryExecutionContext={"Database": "d"},
                                        ResultConfiguration=output)["QueryExecutionId"]
        assert a.start_query_execution(QueryString="SELECT n, s FROM t", ClientRequestToken="t" * 32,
                                       ResultConfiguration=output)["QueryExecutionId"] == query
        found = finished(a, query)
        assert found["Status"]["State"] == "SUCCEEDED", found
        assert found["Statistics"]["DataScannedInBytes"] == 12
        assert found["ResultConfiguration"]["OutputLocation"] == f"s3://athena-out/r/{query}.csv"
        body = s3.get_object(Bucket="athena-out", Key=f"r/{query}.csv")["Body"].read().decode()
        assert body == '"n","s"\n"1","a""b"\n"2",\n'
        first = a.get_query_results(QueryExecutionId=query, MaxResults=2)
        assert [r["Data"] for r in first["ResultSet"]["Rows"]] == [
            [{"VarCharValue": "n"}, {"VarCharValue": "s"}],
            [{"VarCharValue": "1"}, {"VarCharValue": 'a"b'}]]
        assert first["ResultSet"]["ResultSetMetadata"]["ColumnInfo"][1]["Precision"] == 3
        rest = a.get_query_results(QueryExecutionId=query, NextToken=first["NextToken"])
        assert rest["ResultSet"]["Rows"] == [{"Data": [{"VarCharValue": "2"}, {}]}]

        bad = a.start_query_execution(QueryString="SELECT bad", ResultConfiguration=output)["QueryExecutionId"]
        failed = finished(a, bad)["Status"]
        assert (failed["State"], failed["StateChangeReason"]) == ("FAILED", "line 1: bad")
        with pytest.raises(ClientError) as e:
            a.get_query_results(QueryExecutionId=bad)
        assert code(e) == "InvalidRequestException"

        slow = a.start_query_execution(QueryString="SELECT slow", ResultConfiguration=output)["QueryExecutionId"]
        a.stop_query_execution(QueryExecutionId=slow)
        assert finished(a, slow)["Status"]["State"] == "CANCELLED"
        assert a.list_query_executions()["QueryExecutionIds"] == [slow, bad, query]
        batch = a.batch_get_query_execution(QueryExecutionIds=[query, "00000000-0000-0000-0000-000000000000"])
        assert len(batch["QueryExecutions"]) == 1 and len(batch["UnprocessedQueryExecutionIds"]) == 1

        runs = engine.commands("run ")
        assert len(runs) == 1, runs
        assert "trino-fake" in runs[0] and "/etc/trino/catalog" in runs[0]
        assert "AWS_SECRET_ACCESS_KEY=" not in runs[0]
