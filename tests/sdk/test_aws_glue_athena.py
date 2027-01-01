# verifies(L2): aws/glue: CreateDatabase, GetDatabase, GetDatabases, UpdateDatabase, DeleteDatabase, CreateTable, GetTable, GetTables, UpdateTable, DeleteTable, BatchDeleteTable
# verifies(L2): aws/glue: GetTableVersions, GetTableVersion, CreatePartition, BatchCreatePartition, GetPartition, GetPartitions, BatchGetPartition, UpdatePartition, DeletePartition, BatchDeletePartition, GetPartitionIndexes
# verifies(L2): aws/glue: CreateCrawler, GetCrawler, GetCrawlers, ListCrawlers, BatchGetCrawlers, UpdateCrawler, DeleteCrawler, StopCrawler
# verifies(L2): aws/glue: CreateJob, GetJob, GetJobs, ListJobs, BatchGetJobs, UpdateJob, DeleteJob
# verifies(L2): aws/glue: CreateConnection, GetConnection, GetConnections, UpdateConnection, DeleteConnection, TagResource, UntagResource, GetTags
# verifies(L2): aws/athena: CreateWorkGroup, GetWorkGroup, ListWorkGroups, UpdateWorkGroup, DeleteWorkGroup, CreateDataCatalog, GetDataCatalog, ListDataCatalogs, UpdateDataCatalog, DeleteDataCatalog
# verifies(L2): aws/athena: CreateNamedQuery, GetNamedQuery, BatchGetNamedQuery, ListNamedQueries, UpdateNamedQuery, DeleteNamedQuery
# verifies(L2): aws/athena: CreatePreparedStatement, GetPreparedStatement, BatchGetPreparedStatement, ListPreparedStatements, UpdatePreparedStatement, DeletePreparedStatement
# verifies(L2): aws/athena: GetDatabase, ListDatabases, GetTableMetadata, ListTableMetadata, TagResource, UntagResource, ListTagsForResource
"""AWS Glue and Amazon Athena with boto3."""

import threading

from aws_catalogue import client, code, denied, enforce
from conftest import start

ROLE = "arn:aws:iam::000000000000:role/glue"
TABLE = {"Name": "events", "TableType": "EXTERNAL_TABLE",
         "PartitionKeys": [{"Name": "year", "Type": "int"}, {"Name": "region", "Type": "string"}],
         "StorageDescriptor": {"Columns": [{"Name": "id", "Type": "string"}], "Location": "s3://b/events/"}}


def test_glue_catalog_and_athena_metadata(mcle):
    g = client(mcle, "glue")
    g.create_database(DatabaseInput={"Name": "Sales"}, Tags={"env": "t"})
    assert code(g.create_database, DatabaseInput={"Name": "sales"}) == "AlreadyExistsException"
    g.update_database(Name="sales", DatabaseInput={"Name": "sales", "Description": "d"})
    assert g.get_database(Name="SALES")["Database"]["Description"] == "d"
    assert g.get_databases()["DatabaseList"]
    g.create_table(DatabaseName="sales", TableInput=TABLE)
    assert code(g.create_table, DatabaseName="nope", TableInput=TABLE) == "EntityNotFoundException"
    assert [t["Name"] for t in g.get_tables(DatabaseName="sales", Expression="ev*")["TableList"]] == ["events"]
    assert not g.get_tables(DatabaseName="sales", Expression="other|x*")["TableList"]
    g.update_table(DatabaseName="sales", TableInput={**TABLE, "Description": "v2"}, VersionId="0")
    assert code(g.update_table, DatabaseName="sales", TableInput=TABLE, VersionId="0") \
        == "ConcurrentModificationException"
    assert g.get_table(DatabaseName="sales", Name="events")["Table"]["VersionId"] == "1"
    assert [v["VersionId"] for v in g.get_table_versions(DatabaseName="sales", TableName="events")["TableVersions"]] \
        == ["1", "0"]
    assert g.get_table_version(DatabaseName="sales", TableName="events", VersionId="0")["TableVersion"]

    at = {"DatabaseName": "sales", "TableName": "events"}
    assert g.get_partition_indexes(**at)["PartitionIndexDescriptorList"] == []
    g.create_partition(**at, PartitionInput={"Values": ["2023", "eu"]})
    result = g.batch_create_partition(**at, PartitionInputList=[{"Values": ["2024", "eu"]},
                                                               {"Values": ["2024", "us"]},
                                                               {"Values": ["2023", "eu"]}])
    assert [e["ErrorDetail"]["ErrorCode"] for e in result["Errors"]] == ["AlreadyExistsException"]
    assert code(g.create_partition, **at, PartitionInput={"Values": ["2024"]}) == "InvalidInputException"
    found = g.get_partitions(**at, Expression="year > 2023 AND region = 'us'")["Partitions"]
    assert [p["Values"] for p in found] == [["2024", "us"]]
    assert code(g.get_partitions, **at, Expression="region LIKE 'u%'") == "InvalidInputException"
    assert g.get_partition(**at, PartitionValues=["2023", "eu"])["Partition"]
    got = g.batch_get_partition(**at, PartitionsToGet=[{"Values": ["2024", "eu"]}, {"Values": ["1999", "eu"]}])
    assert len(got["Partitions"]) == 1 and len(got["UnprocessedKeys"]) == 1
    g.update_partition(**at, PartitionValueList=["2023", "eu"], PartitionInput={"Values": ["2022", "eu"]})
    g.delete_partition(**at, PartitionValues=["2022", "eu"])
    assert not g.batch_delete_partition(**at, PartitionsToDelete=[{"Values": ["2024", "eu"]}]).get("Errors")

    a = client(mcle, "athena")
    assert "sales" in [d["Name"] for d in a.list_databases(CatalogName="AwsDataCatalog")["DatabaseList"]]
    assert a.get_database(CatalogName="AwsDataCatalog", DatabaseName="sales")["Database"]["Name"] == "sales"
    meta = a.get_table_metadata(CatalogName="AwsDataCatalog", DatabaseName="sales", TableName="events")
    assert meta["TableMetadata"]["Columns"] == [{"Name": "id", "Type": "string"}]
    assert a.list_table_metadata(CatalogName="AwsDataCatalog", DatabaseName="sales")["TableMetadataList"]
    assert code(a.start_query_execution, QueryString="SELECT 1",
                ResultConfiguration={"OutputLocation": "s3://b/o/"}) == "NotImplementedException"

    assert g.batch_delete_table(DatabaseName="sales", TablesToDelete=["gone"])["Errors"]
    g.create_table(DatabaseName="sales", TableInput={"Name": "other"})
    g.delete_table(DatabaseName="sales", Name="other")
    g.delete_database(Name="sales")
    assert code(g.get_table, DatabaseName="sales", Name="events") == "EntityNotFoundException"


def test_glue_crawlers_jobs_connections_and_tags(mcle):
    g = client(mcle, "glue", region="us-west-2")
    g.create_crawler(Name="c", Role=ROLE, DatabaseName="d", Targets={"S3Targets": [{"Path": "s3://b/"}]},
                     Tags={"a": "1"})
    g.update_crawler(Name="c", Description="x", Schedule="cron(0 1 * * ? *)")
    crawler = g.get_crawler(Name="c")["Crawler"]
    assert crawler["State"] == "READY" and crawler["Schedule"]["State"] == "SCHEDULED"
    assert g.list_crawlers(Tags={"a": "1"})["CrawlerNames"] == ["c"]
    assert g.get_crawlers()["Crawlers"] and g.batch_get_crawlers(CrawlerNames=["c", "z"])["CrawlersNotFound"] == ["z"]
    assert code(g.start_crawler, Name="c") == "NotImplementedException"
    assert code(g.stop_crawler, Name="c") == "CrawlerNotRunningException"

    g.create_job(Name="j", Role=ROLE, Command={"Name": "glueetl", "ScriptLocation": "s3://b/s.py"})
    assert g.get_job(JobName="j")["Job"]["MaxRetries"] == 0
    g.update_job(JobName="j", JobUpdate={"Role": ROLE, "Command": {"Name": "pythonshell"}, "MaxRetries": 2})
    assert g.get_job(JobName="j")["Job"]["MaxRetries"] == 2
    assert g.get_jobs()["Jobs"] and g.list_jobs()["JobNames"] == ["j"]
    assert g.batch_get_jobs(JobNames=["j"])["Jobs"]
    assert code(g.start_job_run, JobName="j") == "NotImplementedException"

    connection = {"Name": "db", "ConnectionType": "JDBC",
                  "ConnectionProperties": {"JDBC_CONNECTION_URL": "jdbc:postgresql://h/d", "PASSWORD": "p"}}
    g.create_connection(ConnectionInput=connection)
    assert "PASSWORD" not in g.get_connection(Name="db", HidePassword=True)["Connection"]["ConnectionProperties"]
    g.update_connection(Name="db", ConnectionInput={**connection, "Description": "new"})
    assert g.get_connections()["ConnectionList"][0]["Description"] == "new"

    arn = "arn:aws:glue:us-west-2:000000000000:job/j"
    threads = [threading.Thread(target=g.tag_resource, kwargs={"ResourceArn": arn, "TagsToAdd": {f"k{i}": "v"}})
               for i in range(16)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    g.untag_resource(ResourceArn=arn, TagsToRemove=["k0"])
    assert len(g.get_tags(ResourceArn=arn)["Tags"]) == 15
    assert code(g.get_tags, ResourceArn=arn + "x") == "EntityNotFoundException"

    g.delete_job(JobName="j")
    assert g.delete_job(JobName="j")["JobName"] == "j"
    g.delete_crawler(Name="c")
    g.delete_connection(ConnectionName="db")
    assert code(g.get_connection, Name="db") == "EntityNotFoundException"


def test_athena_definitions(mcle):
    a = client(mcle, "athena", region="eu-central-1")
    a.create_work_group(Name="team", Configuration={"ResultConfiguration": {"OutputLocation": "s3://b/r/"}},
                        Tags=[{"Key": "a", "Value": "1"}])
    assert code(a.create_work_group, Name="team") == "InvalidRequestException"
    a.update_work_group(WorkGroup="team", State="DISABLED", ConfigurationUpdates={
        "EnforceWorkGroupConfiguration": False, "ResultConfigurationUpdates": {"RemoveOutputLocation": True}})
    group = a.get_work_group(WorkGroup="team")["WorkGroup"]
    assert group["State"] == "DISABLED" and group["Configuration"]["ResultConfiguration"] == {}
    assert [w["Name"] for w in a.list_work_groups()["WorkGroups"]] == ["primary", "team"]

    query = a.create_named_query(Name="q", Database="d", QueryString="SELECT 1", WorkGroup="team",
                                 ClientRequestToken="t" * 32)["NamedQueryId"]
    assert a.create_named_query(Name="q", Database="d", QueryString="SELECT 1", WorkGroup="team",
                                ClientRequestToken="t" * 32)["NamedQueryId"] == query
    assert code(a.create_named_query, Name="x", Database="d", QueryString="SELECT 2",
                ClientRequestToken="t" * 32) == "InvalidRequestException"
    a.update_named_query(NamedQueryId=query, Name="q2", QueryString="SELECT 2")
    assert a.get_named_query(NamedQueryId=query)["NamedQuery"]["Name"] == "q2"
    assert a.list_named_queries(WorkGroup="team")["NamedQueryIds"] == [query]
    assert a.batch_get_named_query(NamedQueryIds=[query])["NamedQueries"]

    at = {"StatementName": "s", "WorkGroup": "team"}
    a.create_prepared_statement(**at, QueryStatement="SELECT ?")
    a.update_prepared_statement(**at, QueryStatement="SELECT ?, ?")
    assert a.get_prepared_statement(**at)["PreparedStatement"]["QueryStatement"] == "SELECT ?, ?"
    assert a.list_prepared_statements(WorkGroup="team")["PreparedStatements"]
    assert a.batch_get_prepared_statement(WorkGroup="team", PreparedStatementNames=["s"])["PreparedStatements"]

    assert code(a.delete_work_group, WorkGroup="team") == "InvalidRequestException"
    a.delete_named_query(NamedQueryId=query)
    a.delete_prepared_statement(**at)
    assert code(a.get_prepared_statement, **at) == "ResourceNotFoundException"
    arn = "arn:aws:athena:eu-central-1:000000000000:workgroup/team"
    a.tag_resource(ResourceARN=arn, Tags=[{"Key": "b", "Value": "2"}])
    a.untag_resource(ResourceARN=arn, TagKeys=["a"])
    assert a.list_tags_for_resource(ResourceARN=arn)["Tags"] == [{"Key": "b", "Value": "2"}]
    a.delete_work_group(WorkGroup="team", RecursiveDeleteOption=True)

    a.create_data_catalog(Name="hive", Type="HIVE", Parameters={"metadata-function": "arn:x"})
    a.update_data_catalog(Name="hive", Type="HIVE", Description="h")
    kept = a.get_data_catalog(Name="hive")["DataCatalog"]
    assert kept["Description"] == "h" and kept["Parameters"] == {"metadata-function": "arn:x"}
    assert code(a.update_data_catalog, Name="hive", Type="GLUE") == "InvalidRequestException"
    assert code(a.create_data_catalog, Name="g", Type="GLUE") == "InvalidRequestException"
    assert code(a.create_work_group, Name="low",
                Configuration={"BytesScannedCutoffPerQuery": 10000000,
                               "ResultConfiguration": {"OutputLocation": "nope"}}) == "InvalidRequestException"
    assert [c["CatalogName"] for c in a.list_data_catalogs()["DataCatalogsSummary"]] == ["AwsDataCatalog", "hive"]
    a.delete_data_catalog(Name="hive")


def test_analytics_permissions_under_enforce():
    for url in start():
        arn = "arn:aws:glue:us-east-1:000000000000:"
        g, a = enforce(url, ["glue", "athena"],
                       {"Effect": "Allow", "Action": "glue:*",
                        "Resource": [arn + "catalog", arn + "database/team_*", arn + "table/team_*/*",
                                     arn + "job/team-*"]},
                       {"Effect": "Allow", "Action": "athena:*",
                        "Resource": "arn:aws:athena:us-east-1:000000000000:workgroup/team-*"})
        g.create_database(DatabaseInput={"Name": "team_a"})
        g.create_table(DatabaseName="team_a", TableInput={"Name": "t"})
        denied(g.create_database, DatabaseInput={"Name": "other"})
        denied(g.delete_table, DatabaseName="other", Name="t")
        # Passing a role needs iam:PassRole.
        denied(g.create_job, Name="team-j", Role=ROLE, Command={"Name": "glueetl"})
        a.create_work_group(Name="team-a")
        denied(a.create_work_group, Name="other")
        denied(a.create_named_query, Name="q", Database="d", QueryString="SELECT 1", WorkGroup="primary")
