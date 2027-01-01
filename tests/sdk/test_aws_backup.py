# verifies(L2): aws/backup: CreateBackupVault, DescribeBackupVault, ListBackupVaults, DeleteBackupVault
# verifies(L2): aws/backup: PutBackupVaultAccessPolicy, GetBackupVaultAccessPolicy, DeleteBackupVaultAccessPolicy
# verifies(L2): aws/backup: CreateBackupPlan, GetBackupPlan, UpdateBackupPlan, ListBackupPlans, DeleteBackupPlan
# verifies(L2): aws/backup: CreateBackupSelection, GetBackupSelection, ListBackupSelections, DeleteBackupSelection
# verifies(L2): aws/backup: StartBackupJob, DescribeBackupJob, ListBackupJobs, DescribeRecoveryPoint
# verifies(L2): aws/backup: ListRecoveryPointsByBackupVault, ListRecoveryPointsByResource, DeleteRecoveryPoint
# verifies(L2): aws/backup: StartRestoreJob, DescribeRestoreJob, ListRestoreJobs
# verifies(L2): aws/backup: TagResource, UntagResource, ListTags
import json

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

ROLE = "arn:aws:iam::000000000000:role/backup"


def client(sandbox, name):
    url, sb = sandbox
    return boto3.client(name, endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"],
                        aws_secret_access_key="x", config=Config(retries={"max_attempts": 1}))


def error_of(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def table(sandbox):
    ddb = client(sandbox, "dynamodb")
    arn = ddb.create_table(TableName="orders", KeySchema=[{"AttributeName": "id", "KeyType": "HASH"}],
                           AttributeDefinitions=[{"AttributeName": "id", "AttributeType": "S"}],
                           BillingMode="PAY_PER_REQUEST")["TableDescription"]["TableArn"]
    ddb.put_item(TableName="orders", Item={"id": {"S": "1"}, "total": {"N": "9"}})
    return ddb, arn


def test_jobs_copy_the_data(sandbox):
    backup = client(sandbox, "backup")
    ddb, arn = table(sandbox)
    backup.create_backup_vault(BackupVaultName="vault")
    assert error_of(backup.start_backup_job, BackupVaultName="vault", IamRoleArn=ROLE,
                    ResourceArn="arn:aws:s3:::bucket") == "InvalidParameterValueException"
    job = backup.start_backup_job(BackupVaultName="vault", ResourceArn=arn, IamRoleArn=ROLE, IdempotencyToken="t")
    again = backup.start_backup_job(BackupVaultName="vault", ResourceArn=arn, IamRoleArn=ROLE, IdempotencyToken="t")
    assert again["BackupJobId"] == job["BackupJobId"]
    point = job["RecoveryPointArn"]
    done = backup.describe_backup_job(BackupJobId=job["BackupJobId"])
    assert done["State"] == "COMPLETED" and done["BackupSizeInBytes"] > 0
    assert backup.list_backup_jobs(ByState="COMPLETED")["BackupJobs"][0]["BackupJobId"] == job["BackupJobId"]
    assert backup.describe_recovery_point(BackupVaultName="vault", RecoveryPointArn=point)["ResourceArn"] == arn
    assert backup.list_recovery_points_by_resource(ResourceArn=arn)["RecoveryPoints"][0]["RecoveryPointArn"] == point
    assert len(backup.list_recovery_points_by_backup_vault(BackupVaultName="vault")["RecoveryPoints"]) == 1
    assert backup.describe_backup_vault(BackupVaultName="vault")["NumberOfRecoveryPoints"] == 1

    ddb.delete_item(TableName="orders", Key={"id": {"S": "1"}})
    restore = backup.start_restore_job(RecoveryPointArn=point, IamRoleArn=ROLE,
                                       Metadata={"targetTableName": "restored"})["RestoreJobId"]
    got = backup.describe_restore_job(RestoreJobId=restore)
    assert got["Status"] == "COMPLETED" and got["CreatedResourceArn"].endswith("table/restored")
    assert ddb.get_item(TableName="restored", Key={"id": {"S": "1"}})["Item"]["total"] == {"N": "9"}
    assert backup.list_restore_jobs()["RestoreJobs"][0]["RestoreJobId"] == restore

    assert error_of(backup.delete_backup_vault, BackupVaultName="vault") == "InvalidRequestException"
    backup.delete_recovery_point(BackupVaultName="vault", RecoveryPointArn=point)
    assert error_of(ddb.describe_backup, BackupArn=point) == "BackupNotFoundException"
    backup.delete_backup_vault(BackupVaultName="vault")
    assert backup.list_backup_vaults()["BackupVaultList"] == []


def test_plans_selections_and_policies(sandbox):
    backup = client(sandbox, "backup")
    vault = backup.create_backup_vault(BackupVaultName="vault", BackupVaultTags={"a": "1"})["BackupVaultArn"]
    assert error_of(backup.create_backup_vault, BackupVaultName="vault") == "AlreadyExistsException"
    policy = json.dumps({"Version": "2012-10-17", "Statement": []})
    assert error_of(backup.get_backup_vault_access_policy, BackupVaultName="vault") == "ResourceNotFoundException"
    backup.put_backup_vault_access_policy(BackupVaultName="vault", Policy=policy)
    assert backup.get_backup_vault_access_policy(BackupVaultName="vault")["Policy"] == policy
    backup.delete_backup_vault_access_policy(BackupVaultName="vault")

    rule = {"RuleName": "daily", "TargetBackupVaultName": "vault", "ScheduleExpression": "cron(0 5 * * ? *)"}
    made = backup.create_backup_plan(BackupPlan={"BackupPlanName": "p", "Rules": [rule]})
    plan = made["BackupPlanId"]
    assert backup.get_backup_plan(BackupPlanId=plan)["BackupPlan"]["Rules"][0]["RuleId"]
    changed = backup.update_backup_plan(BackupPlanId=plan, BackupPlan={"BackupPlanName": "p2", "Rules": [rule]})
    assert changed["VersionId"] != made["VersionId"]
    assert backup.list_backup_plans()["BackupPlansList"][0]["BackupPlanName"] == "p2"
    selection = backup.create_backup_selection(BackupPlanId=plan, BackupSelection={
        "SelectionName": "s", "IamRoleArn": ROLE, "Resources": ["*"]})["SelectionId"]
    got = backup.get_backup_selection(BackupPlanId=plan, SelectionId=selection)
    assert got["BackupSelection"]["Resources"] == ["*"]
    assert backup.list_backup_selections(BackupPlanId=plan)["BackupSelectionsList"][0]["SelectionName"] == "s"
    assert error_of(backup.delete_backup_plan, BackupPlanId=plan) == "InvalidRequestException"
    backup.delete_backup_selection(BackupPlanId=plan, SelectionId=selection)
    backup.delete_backup_plan(BackupPlanId=plan)
    assert error_of(backup.get_backup_plan, BackupPlanId=plan) == "ResourceNotFoundException"

    backup.tag_resource(ResourceArn=vault, Tags={"b": "2"})
    backup.untag_resource(ResourceArn=vault, TagKeyList=["a"])
    assert backup.list_tags(ResourceArn=vault)["Tags"] == {"b": "2"}
