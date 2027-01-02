# verifies(L2): aws/glacier: CreateVault, DescribeVault, ListVaults, DeleteVault, UploadArchive, DeleteArchive
# verifies(L2): aws/glacier: InitiateJob, DescribeJob, ListJobs, GetJobOutput
# verifies(L2): aws/glacier: SetVaultNotifications, GetVaultNotifications, DeleteVaultNotifications
# verifies(L2): aws/glacier: SetVaultAccessPolicy, GetVaultAccessPolicy, DeleteVaultAccessPolicy
# verifies(L2): aws/glacier: AddTagsToVault, RemoveTagsFromVault, ListTagsForVault
# verifies(L2): aws/glacier: InitiateMultipartUpload, UploadMultipartPart, CompleteMultipartUpload, AbortMultipartUpload, ListMultipartUploads, ListParts
import io
import json
import time

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError
from botocore.utils import calculate_tree_hash


def client(sandbox, name="glacier"):
    url, sb = sandbox
    return boto3.client(name, endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x",
                        config=Config(retries={"max_attempts": 1}))


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def job(g, vault, **parameters):
    return g.initiate_job(vaultName=vault, jobParameters=parameters)["jobId"]


def test_archives_and_jobs(sandbox):
    g, sns, sqs = client(sandbox), client(sandbox, "sns"), client(sandbox, "sqs")
    assert g.create_vault(vaultName="v")["location"] == "/000000000000/vaults/v"
    g.create_vault(vaultName="v")
    assert g.describe_vault(vaultName="v")["NumberOfArchives"] == 0
    assert [v["VaultName"] for v in g.list_vaults()["VaultList"]] == ["v"]
    q = sqs.create_queue(QueueName="done")["QueueUrl"]
    topic = sns.create_topic(Name="done")["TopicArn"]
    sns.subscribe(TopicArn=topic, Protocol="sqs", Endpoint="arn:aws:sqs:us-east-1:000000000000:done",
                  Attributes={"RawMessageDelivery": "true"})
    g.set_vault_notifications(vaultName="v", vaultNotificationConfig={
        "SNSTopic": topic, "Events": ["ArchiveRetrievalCompleted"]})
    assert g.get_vault_notifications(vaultName="v")["vaultNotificationConfig"]["SNSTopic"] == topic

    body = bytes(range(256)) * 8192 + b"end"
    made = g.upload_archive(vaultName="v", archiveDescription="two chunks", body=body)
    assert made["checksum"] == calculate_tree_hash(io.BytesIO(body))
    assert code(g.upload_archive, vaultName="v", body=b"x", checksum="0" * 64) == "InvalidParameterValueException"
    assert g.describe_vault(vaultName="v")["SizeInBytes"] == len(body)
    assert code(g.delete_vault, vaultName="v") == "InvalidParameterValueException"

    got = job(g, "v", Type="archive-retrieval", ArchiveId=made["archiveId"], Tier="Expedited")
    d = g.describe_job(vaultName="v", jobId=got)
    assert d["Completed"] and d["StatusCode"] == "Succeeded" and d["ArchiveSizeInBytes"] == len(body)
    out = g.get_job_output(vaultName="v", jobId=got)
    assert out["body"].read() == body and out["checksum"] == made["checksum"]
    assert out["archiveDescription"] == "two chunks"
    part = g.get_job_output(vaultName="v", jobId=got, range="bytes=0-1048575")
    assert part["status"] == 206 and part["body"].read() == body[:1048576]
    assert part["contentRange"] == f"bytes 0-1048575/{len(body)}"
    deadline = time.time() + 10
    while not (messages := sqs.receive_message(QueueUrl=q).get("Messages")):
        assert time.time() < deadline
    assert json.loads(messages[0]["Body"])["JobId"] == got

    inventory = job(g, "v", Type="inventory-retrieval")
    listed = json.loads(g.get_job_output(vaultName="v", jobId=inventory)["body"].read())
    assert listed["ArchiveList"][0]["ArchiveId"] == made["archiveId"]
    csv = job(g, "v", Type="inventory-retrieval", Format="CSV")
    assert g.get_job_output(vaultName="v", jobId=csv)["body"].read().startswith(b"ArchiveId,")
    assert len(g.list_jobs(vaultName="v")["JobList"]) == 3
    assert g.list_jobs(vaultName="v", completed="false")["JobList"] == []
    assert code(g.initiate_job, vaultName="v", jobParameters={"Type": "select"}) == "InvalidParameterValueException"
    g.delete_archive(vaultName="v", archiveId=made["archiveId"])
    assert code(g.get_job_output, vaultName="v", jobId=got) == "ResourceNotFoundException"

    g.delete_vault_notifications(vaultName="v")
    assert code(g.get_vault_notifications, vaultName="v") == "ResourceNotFoundException"
    policy = json.dumps({"Version": "2012-10-17", "Statement": []})
    g.set_vault_access_policy(vaultName="v", policy={"Policy": policy})
    assert g.get_vault_access_policy(vaultName="v")["policy"]["Policy"] == policy
    g.delete_vault_access_policy(vaultName="v")
    assert code(g.get_vault_access_policy, vaultName="v") == "ResourceNotFoundException"
    g.add_tags_to_vault(vaultName="v", Tags={"a": "1", "b": "2"})
    g.remove_tags_from_vault(vaultName="v", TagKeys=["a"])
    assert g.list_tags_for_vault(vaultName="v")["Tags"] == {"b": "2"}
    g.delete_vault(vaultName="v")
    assert code(g.describe_vault, vaultName="v") == "ResourceNotFoundException"


def test_multipart_upload(sandbox):
    g = client(sandbox)
    g.create_vault(vaultName="m")
    size = 1 << 20
    body = b"a" * size + b"b" * 10
    up = g.initiate_multipart_upload(vaultName="m", partSize=str(size), archiveDescription="p")["uploadId"]
    g.upload_multipart_part(vaultName="m", uploadId=up, range=f"bytes {size}-{size + 9}/*", body=body[size:])
    assert code(g.complete_multipart_upload, vaultName="m", uploadId=up, archiveSize=str(len(body)),
                checksum=calculate_tree_hash(io.BytesIO(body))) == "InvalidParameterValueException"
    g.upload_multipart_part(vaultName="m", uploadId=up, range=f"bytes 0-{size - 1}/*", body=body[:size])
    parts = g.list_parts(vaultName="m", uploadId=up)
    assert [p["RangeInBytes"] for p in parts["Parts"]] == [f"0-{size - 1}", f"{size}-{size + 9}"]
    assert g.list_multipart_uploads(vaultName="m")["UploadsList"][0]["MultipartUploadId"] == up
    made = g.complete_multipart_upload(vaultName="m", uploadId=up, archiveSize=str(len(body)),
                                       checksum=calculate_tree_hash(io.BytesIO(body)))
    got = job(g, "m", Type="archive-retrieval", ArchiveId=made["archiveId"])
    assert g.get_job_output(vaultName="m", jobId=got)["body"].read() == body
    other = g.initiate_multipart_upload(vaultName="m", partSize=str(size))["uploadId"]
    g.abort_multipart_upload(vaultName="m", uploadId=other)
    assert g.list_multipart_uploads(vaultName="m")["UploadsList"] == []
