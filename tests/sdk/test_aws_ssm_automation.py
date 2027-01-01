# verifies(L2): aws/ssm: CreateDocument, GetDocument, DescribeDocument, ListDocuments, UpdateDocument, UpdateDocumentDefaultVersion, DeleteDocument, DescribeDocumentPermission, ModifyDocumentPermission
# verifies(L2): aws/ssm: SendCommand, ListCommands, CancelCommand, ListCommandInvocations, DescribeInstanceInformation
# verifies(L2): aws/ssm: CreateMaintenanceWindow, GetMaintenanceWindow, DescribeMaintenanceWindows, UpdateMaintenanceWindow, DeleteMaintenanceWindow, RegisterTargetWithMaintenanceWindow, DescribeMaintenanceWindowTargets, UpdateMaintenanceWindowTarget, DeregisterTargetFromMaintenanceWindow, RegisterTaskWithMaintenanceWindow, DescribeMaintenanceWindowTasks, UpdateMaintenanceWindowTask, DeregisterTaskFromMaintenanceWindow
# verifies(L2): aws/ssm: CreatePatchBaseline, GetPatchBaseline, UpdatePatchBaseline, DeletePatchBaseline, DescribePatchBaselines, RegisterPatchBaselineForPatchGroup, DeregisterPatchBaselineForPatchGroup, GetPatchBaselineForPatchGroup
# verifies(L1): aws/ssm: GetCommandInvocation
import json

import pytest
from botocore.exceptions import ClientError

from test_aws_cloudformation import client, code


def failing(call, expected, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    assert code(e) == expected, (code(e), str(e.value))


def ssm_client(sandbox):
    url, sb = sandbox
    return client(url, "ssm", sb["access_key"])


def content(command="echo hi"):
    return json.dumps({"schemaVersion": "2.2", "description": "say hi",
                       "parameters": {"who": {"type": "String", "default": "you"},
                                      "what": {"type": "String"}},
                       "mainSteps": [{"action": "aws:runShellScript", "name": "run",
                                      "inputs": {"runCommand": [command]}}]})


def test_documents(sandbox):
    ssm = ssm_client(sandbox)
    made = ssm.create_document(Name="Say-Hi", Content=content(), DocumentType="Command",
                               Tags=[{"Key": "team", "Value": "a"}])["DocumentDescription"]
    assert made["DocumentVersion"] == "1" and made["SchemaVersion"] == "2.2"
    assert made["Description"] == "say hi" and {p["Name"] for p in made["Parameters"]} == {"who", "what"}
    failing(ssm.create_document, "DocumentAlreadyExists", Name="Say-Hi", Content=content())
    failing(ssm.create_document, "InvalidDocumentContent", Name="Bad", Content="a: b")
    failing(ssm.create_document, "InvalidDocumentSchemaVersion", Name="Bad",
            Content=json.dumps({"schemaVersion": "0.1"}))
    assert ssm.get_document(Name="Say-Hi")["Content"] == content()
    failing(ssm.get_document, "InvalidDocument", Name="Nope")
    failing(ssm.update_document, "DuplicateDocumentContent", Name="Say-Hi", Content=content(),
            DocumentVersion="$LATEST")
    two = ssm.update_document(Name="Say-Hi", Content=content("echo two"), DocumentVersion="$LATEST",
                              VersionName="two")["DocumentDescription"]
    assert two["DocumentVersion"] == "2" and two["DefaultVersion"] == "1"
    assert ssm.get_document(Name="Say-Hi")["DocumentVersion"] == "1"
    changed = ssm.update_document_default_version(Name="Say-Hi", DocumentVersion="2")["Description"]
    assert changed["DefaultVersionName"] == "two"
    assert ssm.describe_document(Name="Say-Hi")["Document"]["DocumentVersion"] == "2"
    failing(ssm.delete_document, "InvalidDocumentOperation", Name="Say-Hi", DocumentVersion="2")

    mine = ssm.list_documents(Filters=[{"Key": "Owner", "Values": ["Self"]}])["DocumentIdentifiers"]
    assert [d["Name"] for d in mine] == ["Say-Hi"]
    amazon = ssm.list_documents(DocumentFilterList=[{"key": "Owner", "value": "Amazon"}])
    assert "AWS-RunShellScript" in [d["Name"] for d in amazon["DocumentIdentifiers"]]
    tagged = ssm.list_documents(Filters=[{"Key": "tag:team", "Values": ["a"]}])["DocumentIdentifiers"]
    assert len(tagged) == 1
    ssm.add_tags_to_resource(ResourceType="Document", ResourceId="Say-Hi", Tags=[{"Key": "env", "Value": "x"}])
    ssm.remove_tags_from_resource(ResourceType="Document", ResourceId="Say-Hi", TagKeys=["team"])
    assert ssm.list_tags_for_resource(ResourceType="Document", ResourceId="Say-Hi")["TagList"] == [
        {"Key": "env", "Value": "x"}]

    ssm.modify_document_permission(Name="Say-Hi", PermissionType="Share", AccountIdsToAdd=["111122223333"])
    shared = ssm.describe_document_permission(Name="Say-Hi", PermissionType="Share")
    assert shared["AccountIds"] == ["111122223333"]
    failing(ssm.delete_document, "InvalidDocumentOperation", Name="Say-Hi")
    ssm.modify_document_permission(Name="Say-Hi", PermissionType="Share", AccountIdsToRemove=["111122223333"])
    ssm.delete_document(Name="Say-Hi")
    failing(ssm.describe_document, "InvalidDocument", Name="Say-Hi")
    failing(ssm.delete_document, "InvalidDocumentOperation", Name="AWS-RunShellScript")


def test_run_command(sandbox):
    ssm = ssm_client(sandbox)
    assert ssm.describe_instance_information()["InstanceInformationList"] == []
    failing(ssm.send_command, "InvalidInstanceId", DocumentName="AWS-RunShellScript",
            InstanceIds=["i-0123456789abcdef0"], Parameters={"commands": ["ls"]})
    targets = [{"Key": "tag:role", "Values": ["web"]}]
    failing(ssm.send_command, "InvalidParameters", DocumentName="AWS-RunShellScript", Targets=targets)
    failing(ssm.send_command, "InvalidParameters", DocumentName="AWS-RunShellScript", Targets=targets,
            Parameters={"commands": ["ls"], "nope": ["1"]})
    failing(ssm.send_command, "InvalidDocument", DocumentName="Nope", Targets=targets)
    command = ssm.send_command(DocumentName="AWS-RunShellScript", Targets=targets, Comment="c",
                               Parameters={"commands": ["ls"]})["Command"]
    cid = command["CommandId"]
    assert command["Status"] == "Success" and command["TargetCount"] == 0
    assert command["StatusDetails"] == "NoInstancesInTag"
    assert [c["CommandId"] for c in ssm.list_commands(CommandId=cid)["Commands"]] == [cid]
    assert ssm.list_commands(Filters=[{"key": "Status", "value": "Failed"}])["Commands"] == []
    assert ssm.list_command_invocations(CommandId=cid)["CommandInvocations"] == []
    failing(ssm.get_command_invocation, "InvocationDoesNotExist", CommandId=cid, InstanceId="i-0123456789abcdef0")
    ssm.cancel_command(CommandId=cid)
    failing(ssm.cancel_command, "InvalidCommandId", CommandId="00000000-0000-0000-0000-000000000000")


def test_maintenance_windows(sandbox):
    ssm = ssm_client(sandbox)
    args = dict(Name="weekly", Schedule="cron(0 2 ? * SUN *)", Duration=3, Cutoff=1,
                AllowUnassociatedTargets=False)
    wid = ssm.create_maintenance_window(**args, ClientToken="t1")["WindowId"]
    assert ssm.create_maintenance_window(**args, ClientToken="t1")["WindowId"] == wid
    failing(ssm.create_maintenance_window, "IdempotentParameterMismatch", **{**args, "Name": "other"},
            ClientToken="t1")
    failing(ssm.create_maintenance_window, "ValidationException", **{**args, "Cutoff": 3})
    failing(ssm.create_maintenance_window, "ValidationException", **{**args, "Schedule": "daily"})
    got = ssm.get_maintenance_window(WindowId=wid)
    assert got["Enabled"] and got["Duration"] == 3 and got["CreatedDate"]
    found = ssm.describe_maintenance_windows(Filters=[{"Key": "Name", "Values": ["weekly"]}])["WindowIdentities"]
    assert found[0]["WindowId"] == wid
    assert ssm.update_maintenance_window(WindowId=wid, Enabled=False)["Enabled"] is False
    failing(ssm.update_maintenance_window, "ValidationException", WindowId=wid, Replace=True, Name="xyz")

    target = ssm.register_target_with_maintenance_window(
        WindowId=wid, ResourceType="INSTANCE", Targets=[{"Key": "tag:role", "Values": ["web"]}])["WindowTargetId"]
    ssm.update_maintenance_window_target(WindowId=wid, WindowTargetId=target, OwnerInformation="me")
    targets = ssm.describe_maintenance_window_targets(WindowId=wid)["Targets"]
    assert targets[0]["OwnerInformation"] == "me" and targets[0]["ResourceType"] == "INSTANCE"

    task = ssm.register_task_with_maintenance_window(
        WindowId=wid, TaskType="RUN_COMMAND", TaskArn="AWS-RunShellScript",
        Targets=[{"Key": "WindowTargetIds", "Values": [target]}], MaxConcurrency="1", MaxErrors="1",
        TaskInvocationParameters={"RunCommand": {"Parameters": {"commands": ["ls"]}}})["WindowTaskId"]
    assert ssm.update_maintenance_window_task(WindowId=wid, WindowTaskId=task, Priority=5)["Priority"] == 5
    tasks = ssm.describe_maintenance_window_tasks(WindowId=wid)["Tasks"]
    assert tasks[0]["Type"] == "RUN_COMMAND" and tasks[0]["Priority"] == 5
    failing(ssm.deregister_target_from_maintenance_window, "TargetInUseException",
            WindowId=wid, WindowTargetId=target, Safe=True)
    ssm.deregister_task_from_maintenance_window(WindowId=wid, WindowTaskId=task)
    ssm.deregister_target_from_maintenance_window(WindowId=wid, WindowTargetId=target)
    ssm.delete_maintenance_window(WindowId=wid)
    failing(ssm.get_maintenance_window, "DoesNotExistException", WindowId=wid)


def test_patch_baselines(sandbox):
    ssm = ssm_client(sandbox)
    rules = {"PatchRules": [{"PatchFilterGroup": {"PatchFilters": [{"Key": "PRODUCT", "Values": ["*"]}]},
                             "ApproveAfterDays": 7}]}
    bid = ssm.create_patch_baseline(Name="linux", OperatingSystem="AMAZON_LINUX_2023",
                                    ApprovalRules=rules)["BaselineId"]
    got = ssm.get_patch_baseline(BaselineId=bid)
    assert got["ApprovalRules"]["PatchRules"][0]["ApproveAfterDays"] == 7 and got["PatchGroups"] == []
    changed = ssm.update_patch_baseline(BaselineId=bid, Description="d", ApprovedPatches=["kernel"])
    assert changed["Description"] == "d" and changed["ApprovedPatches"] == ["kernel"]
    listed = ssm.describe_patch_baselines(Filters=[{"Key": "OWNER", "Values": ["Self"]}])["BaselineIdentities"]
    assert [b["BaselineId"] for b in listed] == [bid]
    default = ssm.get_patch_baseline_for_patch_group(PatchGroup="web", OperatingSystem="AMAZON_LINUX_2023")
    assert default["BaselineId"] != bid
    assert ssm.get_patch_baseline(BaselineId=default["BaselineId"])["OperatingSystem"] == "AMAZON_LINUX_2023"
    ssm.register_patch_baseline_for_patch_group(BaselineId=bid, PatchGroup="web")
    failing(ssm.register_patch_baseline_for_patch_group, "AlreadyExistsException", BaselineId=bid, PatchGroup="web")
    assert ssm.get_patch_baseline_for_patch_group(
        PatchGroup="web", OperatingSystem="AMAZON_LINUX_2023")["BaselineId"] == bid
    failing(ssm.delete_patch_baseline, "ResourceInUseException", BaselineId=bid)
    ssm.deregister_patch_baseline_for_patch_group(BaselineId=bid, PatchGroup="web")
    ssm.delete_patch_baseline(BaselineId=bid)
    failing(ssm.get_patch_baseline, "DoesNotExistException", BaselineId=bid)
