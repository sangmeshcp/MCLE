# verifies(L2): aws/s3tables: CreateTableBucket, GetTableBucket, ListTableBuckets, DeleteTableBucket
# verifies(L2): aws/s3tables: GetTableBucketEncryption, PutTableBucketEncryption, DeleteTableBucketEncryption
# verifies(L2): aws/s3tables: GetTableBucketMaintenanceConfiguration, PutTableBucketMaintenanceConfiguration
# verifies(L2): aws/s3tables: CreateNamespace, GetNamespace, ListNamespaces, DeleteNamespace, CreateTable, GetTable
# verifies(L2): aws/s3tables: ListTables, RenameTable, DeleteTable, GetTableEncryption, GetTableMetadataLocation
# verifies(L2): aws/s3tables: UpdateTableMetadataLocation, GetTableMaintenanceConfiguration
# verifies(L2): aws/s3tables: PutTableMaintenanceConfiguration, TagResource, UntagResource, ListTagsForResource
"""S3 Tables over boto3."""
import uuid

import pytest
from botocore.exceptions import ClientError

from test_aws_iam_resources import client


def code(error):
    return error.value.response["Error"]["Code"]


def test_buckets_namespaces_and_tables(mcle):
    s3t = client(mcle, "s3tables")
    name = f"tables-{uuid.uuid4().hex[:8]}"
    arn = s3t.create_table_bucket(name=name)["arn"]
    with pytest.raises(ClientError) as e:
        s3t.create_table_bucket(name=name)
    assert code(e) == "ConflictException"
    assert s3t.get_table_bucket(tableBucketARN=arn)["name"] == name
    assert [b["arn"] for b in s3t.list_table_buckets(prefix=name)["tableBuckets"]] == [arn]
    assert s3t.get_table_bucket_encryption(tableBucketARN=arn)["encryptionConfiguration"]["sseAlgorithm"] == "AES256"
    s3t.put_table_bucket_encryption(tableBucketARN=arn, encryptionConfiguration={
        "sseAlgorithm": "aws:kms", "kmsKeyArn": "arn:aws:kms:us-east-1:000000000000:key/k"})
    assert s3t.get_table_bucket_encryption(tableBucketARN=arn)["encryptionConfiguration"]["sseAlgorithm"] == "aws:kms"
    s3t.delete_table_bucket_encryption(tableBucketARN=arn)
    s3t.put_table_bucket_maintenance_configuration(
        tableBucketARN=arn, type="icebergUnreferencedFileRemoval", value={"status": "disabled"})
    kept = s3t.get_table_bucket_maintenance_configuration(tableBucketARN=arn)["configuration"]
    assert kept["icebergUnreferencedFileRemoval"]["status"] == "disabled"

    s3t.create_namespace(tableBucketARN=arn, namespace=["sales"])
    s3t.create_namespace(tableBucketARN=arn, namespace=["archive"])
    assert s3t.get_namespace(tableBucketARN=arn, namespace="sales")["namespace"] == ["sales"]
    first = s3t.list_namespaces(tableBucketARN=arn, maxNamespaces=1)
    rest = s3t.list_namespaces(tableBucketARN=arn, continuationToken=first["continuationToken"])
    assert [n["namespace"][0] for n in first["namespaces"] + rest["namespaces"]] == ["archive", "sales"]

    made = s3t.create_table(tableBucketARN=arn, namespace="sales", name="orders", format="ICEBERG",
                            tags={"a": "1"})
    table = {"tableBucketARN": arn, "namespace": "sales", "name": "orders"}
    got = s3t.get_table(**table)
    assert got["tableARN"] == made["tableARN"] and got["warehouseLocation"].endswith("--table-s3")
    assert s3t.get_table(tableArn=made["tableARN"])["name"] == "orders"
    assert s3t.get_table_encryption(**table)["encryptionConfiguration"]["sseAlgorithm"] == "AES256"
    s3t.put_table_maintenance_configuration(**table, type="icebergCompaction", value={
        "status": "enabled", "settings": {"icebergCompaction": {"targetFileSizeMB": 128}}})
    kept = s3t.get_table_maintenance_configuration(**table)["configuration"]
    assert kept["icebergCompaction"]["settings"]["icebergCompaction"]["targetFileSizeMB"] == 128

    location = got["warehouseLocation"] + "/metadata/v1.json"
    with pytest.raises(ClientError) as e:
        s3t.update_table_metadata_location(**table, versionToken="stale", metadataLocation=location)
    assert code(e) == "ConflictException"
    token = s3t.update_table_metadata_location(
        **table, versionToken=made["versionToken"], metadataLocation=location)["versionToken"]
    assert s3t.get_table_metadata_location(**table)["metadataLocation"] == location

    s3t.tag_resource(resourceArn=made["tableARN"], tags={"b": "2"})
    s3t.untag_resource(resourceArn=made["tableARN"], tagKeys=["a"])
    assert s3t.list_tags_for_resource(resourceArn=made["tableARN"])["tags"] == {"b": "2"}

    for delete, args in [(s3t.delete_namespace, {"tableBucketARN": arn, "namespace": "sales"}),
                         (s3t.delete_table_bucket, {"tableBucketARN": arn})]:
        with pytest.raises(ClientError) as e:
            delete(**args)
        assert code(e) == "ConflictException"
    s3t.rename_table(**table, newName="old_orders", newNamespaceName="archive", versionToken=token)
    listed = s3t.list_tables(tableBucketARN=arn)["tables"]
    assert [(t["namespace"][0], t["name"]) for t in listed] == [("archive", "old_orders")]
    s3t.delete_table(tableBucketARN=arn, namespace="archive", name="old_orders")
    for namespace in ("sales", "archive"):
        s3t.delete_namespace(tableBucketARN=arn, namespace=namespace)
    s3t.delete_table_bucket(tableBucketARN=arn)
    with pytest.raises(ClientError) as e:
        s3t.get_table_bucket(tableBucketARN=arn)
    assert code(e) == "NotFoundException"
