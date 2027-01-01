"""Glue beyond tables: indexes, functions, statistics, the schema registry and definitions."""

import json

from aws_catalogue import client, code

ROLE = "arn:aws:iam::000000000000:role/glue"


def avro(*fields):
    return json.dumps({"type": "record", "name": "r", "fields": list(fields)})


ID = {"name": "id", "type": "int"}


def test_indexes_functions_and_statistics(mcle):
    # verifies(L2): aws/glue: CreatePartitionIndex, GetPartitionIndexes, DeletePartitionIndex, BatchUpdatePartition
    # verifies(L2): aws/glue: CreateUserDefinedFunction, GetUserDefinedFunction, GetUserDefinedFunctions, UpdateUserDefinedFunction, DeleteUserDefinedFunction
    # verifies(L2): aws/glue: UpdateColumnStatisticsForTable, GetColumnStatisticsForTable, DeleteColumnStatisticsForTable
    # verifies(L2): aws/glue: UpdateColumnStatisticsForPartition, GetColumnStatisticsForPartition, DeleteColumnStatisticsForPartition
    g = client(mcle, "glue", region="ap-south-1")
    g.create_database(DatabaseInput={"Name": "d"})
    table = {"Name": "t", "PartitionKeys": [{"Name": "day", "Type": "string"}],
             "StorageDescriptor": {"Columns": [{"Name": "id", "Type": "int"}]}}
    at = {"DatabaseName": "d", "TableName": "t"}
    g.create_table(DatabaseName="d", TableInput=table, PartitionIndexes=[{"IndexName": "i", "Keys": ["day"]}])
    g.create_partition_index(**at, PartitionIndex={"IndexName": "j", "Keys": ["day"]})
    found = g.get_partition_indexes(**at)["PartitionIndexDescriptorList"]
    assert [i["IndexName"] for i in found] == ["i", "j"] and found[0]["Keys"] == [{"Name": "day", "Type": "string"}]
    assert code(g.create_partition_index, **at, PartitionIndex={"IndexName": "j", "Keys": ["day"]}) == "AlreadyExistsException"
    assert code(g.create_partition_index, **at, PartitionIndex={"IndexName": "k", "Keys": ["id"]}) == "InvalidInputException"
    g.delete_partition_index(**at, IndexName="i")
    assert code(g.delete_partition_index, **at, IndexName="i") == "EntityNotFoundException"

    g.create_partition(**at, PartitionInput={"Values": ["1"]})
    failed = g.batch_update_partition(**at, Entries=[
        {"PartitionValueList": ["1"], "PartitionInput": {"Values": ["2"]}},
        {"PartitionValueList": ["9"], "PartitionInput": {"Values": ["9"]}}])["Errors"]
    assert [e["PartitionValueList"] for e in failed] == [["9"]]
    assert g.get_partition(**at, PartitionValues=["2"])["Partition"]["Values"] == ["2"]

    stats = {"ColumnName": "id", "ColumnType": "int", "AnalyzedTime": 0, "StatisticsData": {
        "Type": "LONG", "LongColumnStatisticsData": {"NumberOfNulls": 0, "NumberOfDistinctValues": 3}}}
    other = {**stats, "ColumnName": "nope"}
    assert len(g.update_column_statistics_for_table(**at, ColumnStatisticsList=[stats, other])["Errors"]) == 1
    got = g.get_column_statistics_for_table(**at, ColumnNames=["id", "nope"])
    assert got["ColumnStatisticsList"][0]["ColumnName"] == "id" and got["Errors"][0]["ColumnName"] == "nope"
    g.delete_column_statistics_for_table(**at, ColumnName="id")
    assert code(g.delete_column_statistics_for_table, **at, ColumnName="id") == "EntityNotFoundException"
    part = {**at, "PartitionValues": ["2"]}
    g.update_column_statistics_for_partition(**part, ColumnStatisticsList=[stats])
    assert g.get_column_statistics_for_partition(**part, ColumnNames=["id"])["ColumnStatisticsList"]
    g.delete_column_statistics_for_partition(**part, ColumnName="id")

    function = {"FunctionName": "f", "ClassName": "a.B", "OwnerName": "o", "OwnerType": "USER"}
    g.create_user_defined_function(DatabaseName="d", FunctionInput=function)
    assert code(g.create_user_defined_function, DatabaseName="d", FunctionInput=function) == "AlreadyExistsException"
    g.update_user_defined_function(DatabaseName="d", FunctionName="f", FunctionInput={**function, "ClassName": "a.C"})
    assert g.get_user_defined_function(DatabaseName="d", FunctionName="f")["UserDefinedFunction"]["ClassName"] == "a.C"
    assert g.get_user_defined_functions(DatabaseName="d", Pattern="f*")["UserDefinedFunctions"]
    assert not g.get_user_defined_functions(Pattern="z*")["UserDefinedFunctions"]
    g.delete_user_defined_function(DatabaseName="d", FunctionName="f")
    assert code(g.get_user_defined_function, DatabaseName="d", FunctionName="f") == "EntityNotFoundException"


def test_schema_registry(mcle):
    # verifies(L2): aws/glue: CreateRegistry, GetRegistry, ListRegistries, UpdateRegistry, DeleteRegistry
    # verifies(L2): aws/glue: CreateSchema, GetSchema, ListSchemas, UpdateSchema, DeleteSchema, RegisterSchemaVersion
    # verifies(L2): aws/glue: GetSchemaVersion, GetSchemaByDefinition, ListSchemaVersions, DeleteSchemaVersions, CheckSchemaVersionValidity
    # verifies(L2): aws/glue: PutSchemaVersionMetadata, QuerySchemaVersionMetadata, RemoveSchemaVersionMetadata
    g = client(mcle, "glue", region="ap-south-1")
    g.create_registry(RegistryName="reg", Tags={"a": "1"})
    assert code(g.create_registry, RegistryName="reg") == "AlreadyExistsException"
    g.update_registry(RegistryId={"RegistryName": "reg"}, Description="d")
    assert g.get_registry(RegistryId={"RegistryName": "reg"})["Description"] == "d"
    assert [r["RegistryName"] for r in g.list_registries()["Registries"]] == ["reg"]

    created = g.create_schema(RegistryId={"RegistryName": "reg"}, SchemaName="s", DataFormat="AVRO",
                              SchemaDefinition=avro(ID))
    assert created["Compatibility"] == "BACKWARD" and created["SchemaVersionStatus"] == "AVAILABLE"
    sid = {"SchemaArn": created["SchemaArn"]}
    assert g.get_tags(ResourceArn=created["SchemaArn"])["Tags"] == {}
    same = g.register_schema_version(SchemaId=sid, SchemaDefinition=avro(ID))
    assert same["VersionNumber"] == 1
    # A new field without a default cannot read the old data.
    bad = g.register_schema_version(SchemaId=sid, SchemaDefinition=avro(ID, {"name": "n", "type": "string"}))
    assert bad["Status"] == "FAILURE" and bad["VersionNumber"] == 2
    good = avro(ID, {"name": "n", "type": "string", "default": ""})
    assert g.register_schema_version(SchemaId=sid, SchemaDefinition=good)["Status"] == "AVAILABLE"
    assert g.get_schema(SchemaId=sid)["LatestSchemaVersion"] == 3
    latest = g.get_schema_version(SchemaId=sid, SchemaVersionNumber={"LatestVersion": True})
    assert latest["VersionNumber"] == 3
    assert g.get_schema_version(SchemaVersionId=latest["SchemaVersionId"])["SchemaDefinition"] == good
    assert g.get_schema_by_definition(SchemaId=sid, SchemaDefinition=avro(ID))["Status"] == "AVAILABLE"
    assert len(g.list_schema_versions(SchemaId=sid)["Schemas"]) == 3
    assert [s["SchemaName"] for s in g.list_schemas()["Schemas"]] == ["s"]

    version = {"SchemaVersionId": latest["SchemaVersionId"]}
    for value in ("one", "two"):
        g.put_schema_version_metadata(**version, MetadataKeyValue={"MetadataKey": "k", "MetadataValue": value})
    info = g.query_schema_version_metadata(**version)["MetadataInfoMap"]["k"]
    assert info["MetadataValue"] == "two" and info["OtherMetadataValueList"][0]["MetadataValue"] == "one"
    g.remove_schema_version_metadata(**version, MetadataKeyValue={"MetadataKey": "k", "MetadataValue": "one"})
    assert "OtherMetadataValueList" not in g.query_schema_version_metadata(**version)["MetadataInfoMap"]["k"]

    errors = g.delete_schema_versions(SchemaId=sid, Versions="1-2")["SchemaVersionErrors"]
    assert [e["VersionNumber"] for e in errors] == [1]
    assert g.update_schema(SchemaId=sid, Compatibility="NONE", SchemaVersionNumber={"VersionNumber": 3})
    assert g.get_schema(SchemaId=sid)["Compatibility"] == "NONE"
    assert g.check_schema_version_validity(DataFormat="AVRO", SchemaDefinition=avro(ID))["Valid"]
    assert not g.check_schema_version_validity(DataFormat="AVRO", SchemaDefinition="{}")["Valid"]
    assert code(g.create_schema, SchemaName="j", DataFormat="JSON", SchemaDefinition="{}") == "InvalidInputException"
    assert g.create_schema(SchemaName="j", DataFormat="JSON", Compatibility="NONE",
                           SchemaDefinition="{}")["RegistryName"] == "default-registry"
    g.delete_schema(SchemaId=sid)
    assert code(g.get_schema, SchemaId=sid) == "EntityNotFoundException"
    g.delete_registry(RegistryId={"RegistryName": "reg"})
    assert code(g.get_registry, RegistryId={"RegistryName": "reg"}) == "EntityNotFoundException"


def test_definitions(mcle):
    # verifies(L2): aws/glue: CreateClassifier, UpdateClassifier, GetClassifier, GetClassifiers, DeleteClassifier
    # verifies(L2): aws/glue: CreateSecurityConfiguration, GetSecurityConfiguration, GetSecurityConfigurations, DeleteSecurityConfiguration
    # verifies(L2): aws/glue: CreateTrigger, UpdateTrigger, GetTrigger, GetTriggers, DeleteTrigger
    # verifies(L2): aws/glue: CreateWorkflow, UpdateWorkflow, GetWorkflow, ListWorkflows, DeleteWorkflow
    # verifies(L2): aws/glue: ImportCatalogToGlue, GetCatalogImportStatus
    # verifies(L1): aws/glue: GetJobRuns, GetJobRun, ListCrawls, StopTrigger
    # verifies(L1): aws/glue: PutResourcePolicy, GetResourcePolicy, DeleteResourcePolicy, CreateCatalog, GetCatalog, GetCatalogs, DeleteCatalog
    g = client(mcle, "glue", region="ap-south-1")
    g.create_classifier(CsvClassifier={"Name": "c", "Delimiter": ","})
    g.update_classifier(CsvClassifier={"Name": "c", "Delimiter": ";"})
    assert g.get_classifier(Name="c")["Classifier"]["CsvClassifier"]["Version"] == 2
    assert g.get_classifiers()["Classifiers"]
    g.delete_classifier(Name="c")
    assert code(g.get_classifier, Name="c") == "EntityNotFoundException"

    g.create_security_configuration(Name="s", EncryptionConfiguration={})
    assert g.get_security_configuration(Name="s")["SecurityConfiguration"]["Name"] == "s"
    assert g.get_security_configurations()["SecurityConfigurations"]
    g.delete_security_configuration(Name="s")

    g.create_job(Name="j", Role=ROLE, Command={"Name": "glueetl"})
    g.create_workflow(Name="w", Description="x")
    g.update_workflow(Name="w", Description="y")
    assert g.get_workflow(Name="w")["Workflow"]["Description"] == "y"
    assert g.list_workflows()["Workflows"] == ["w"]
    trigger = {"Name": "t", "Type": "SCHEDULED", "Actions": [{"JobName": "j"}], "WorkflowName": "w"}
    assert code(g.create_trigger, **trigger) == "InvalidInputException"
    g.create_trigger(**trigger, Schedule="cron(0 1 * * ? *)")
    g.update_trigger(Name="t", TriggerUpdate={"Description": "n"})
    assert g.get_trigger(Name="t")["Trigger"]["Description"] == "n"
    assert g.get_triggers(DependentJobName="j")["Triggers"] and not g.get_triggers(DependentJobName="z")["Triggers"]
    assert code(g.start_trigger, Name="t") == "NotImplementedException"
    g.stop_trigger(Name="t")
    assert g.get_trigger(Name="t")["Trigger"]["State"] == "DEACTIVATED"
    g.delete_trigger(Name="t")
    g.delete_workflow(Name="w")
    assert code(g.get_workflow, Name="w") == "EntityNotFoundException"

    assert g.get_job_runs(JobName="j")["JobRuns"] == []
    assert code(g.get_job_run, JobName="j", RunId="jr_1") == "EntityNotFoundException"
    g.create_crawler(Name="c", Role=ROLE, DatabaseName="d", Targets={})
    assert g.list_crawls(CrawlerName="c")["Crawls"] == []

    policy = json.dumps({"Version": "2012-10-17", "Statement": []})
    g.put_resource_policy(PolicyInJson=policy)
    assert g.get_resource_policy()["PolicyInJson"] == policy
    g.delete_resource_policy()
    assert code(g.get_resource_policy) == "EntityNotFoundException"
    g.create_catalog(Name="other", CatalogInput={"Description": "o"})
    assert g.get_catalogs()["CatalogList"][0]["CatalogId"] == "000000000000:other"
    assert g.get_catalog(CatalogId="000000000000:other")["Catalog"]["Name"] == "other"
    g.delete_catalog(CatalogId="000000000000:other")
    assert g.get_catalog_import_status()["ImportStatus"]["ImportCompleted"]
    g.import_catalog_to_glue()
