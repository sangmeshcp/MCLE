# verifies(L2): aws/cloudformation: CreateStackSet, UpdateStackSet, DescribeStackSet, ListStackSets, DeleteStackSet
# verifies(L2): aws/cloudformation: CreateStackInstances, UpdateStackInstances, DeleteStackInstances, DescribeStackInstance, ListStackInstances
# verifies(L2): aws/cloudformation: DescribeStackSetOperation, ListStackSetOperations, ListStackSetOperationResults
# verifies(L1): aws/cloudformation: RegisterType, DeregisterType, DescribeType, DescribeTypeRegistration, ListTypeRegistrations
# verifies(L1): aws/cloudformation: ListTypeVersions, ListTypes, SetTypeDefaultVersion
"""CloudFormation stack sets, which deploy real stacks, and the type registry."""
import json
import time

from aws_catalogue import client, code

TEMPLATE = json.dumps({
    "Parameters": {"Name": {"Type": "String"}, "Suffix": {"Type": "String", "Default": "q"}},
    "Resources": {"Queue": {"Type": "AWS::SQS::Queue",
                            "Properties": {"QueueName": {"Fn::Sub": "${Name}-${Suffix}"}}}},
})
BROKEN = json.dumps({"Resources": {"Fn": {"Type": "AWS::Lambda::Function", "Properties": {}}}})
ACCOUNT = "000000000000"
OTHER = "111111111111"


def done(cfn, name, operation):
    for _ in range(200):
        got = cfn.describe_stack_set_operation(StackSetName=name, OperationId=operation)["StackSetOperation"]
        if got["Status"] != "RUNNING":
            return got["Status"]
        time.sleep(0.05)
    raise AssertionError("operation did not finish")


def queues(mcle, region):
    urls = client(mcle, "sqs", region=region).list_queues().get("QueueUrls", [])
    return sorted(u.rsplit("/", 1)[1] for u in urls)


def test_stack_sets_deploy_stacks(mcle):
    cfn = client(mcle, "cloudformation")
    made = cfn.create_stack_set(StackSetName="fleet", TemplateBody=TEMPLATE,
                                Parameters=[{"ParameterKey": "Name", "ParameterValue": "fleet"}])
    assert made["StackSetId"].startswith("fleet:")
    assert code(cfn.create_stack_set, StackSetName="fleet",
                TemplateBody=TEMPLATE, Parameters=[{"ParameterKey": "Name", "ParameterValue": "x"}]) \
        == "NameAlreadyExistsException"
    op = cfn.create_stack_instances(StackSetName="fleet", Accounts=[ACCOUNT], Regions=["sa-east-1", "eu-west-3"])
    assert done(cfn, "fleet", op["OperationId"]) == "SUCCEEDED"
    assert queues(mcle, "sa-east-1") == ["fleet-q"] and queues(mcle, "eu-west-3") == ["fleet-q"]
    listed = cfn.list_stack_instances(StackSetName="fleet")["Summaries"]
    assert [i["Status"] for i in listed] == ["CURRENT", "CURRENT"]
    stack = client(mcle, "cloudformation", region="sa-east-1").describe_stacks(StackName=listed[0]["StackId"])
    assert stack["Stacks"][0]["StackStatus"] == "CREATE_COMPLETE"
    assert cfn.describe_stack_set(StackSetName="fleet")["StackSet"]["Regions"] == ["eu-west-3", "sa-east-1"]

    op = cfn.update_stack_instances(StackSetName="fleet", Accounts=[ACCOUNT], Regions=["eu-west-3"],
                                    ParameterOverrides=[{"ParameterKey": "Suffix", "ParameterValue": "eu"}])
    assert done(cfn, "fleet", op["OperationId"]) == "SUCCEEDED"
    assert queues(mcle, "eu-west-3") == ["fleet-eu"]
    op = cfn.update_stack_set(StackSetName="fleet", UsePreviousTemplate=True,
                              Parameters=[{"ParameterKey": "Name", "ParameterValue": "two"}])
    assert done(cfn, "fleet", op["OperationId"]) == "SUCCEEDED"
    assert queues(mcle, "sa-east-1") == ["two-q"] and queues(mcle, "eu-west-3") == ["two-eu"]
    got = cfn.describe_stack_instance(StackSetName="fleet", StackInstanceAccount=ACCOUNT,
                                      StackInstanceRegion="eu-west-3")["StackInstance"]
    assert got["ParameterOverrides"] == [{"ParameterKey": "Suffix", "ParameterValue": "eu"}]
    assert len(cfn.list_stack_set_operations(StackSetName="fleet")["Summaries"]) == 3

    assert code(cfn.delete_stack_set, StackSetName="fleet") == "StackSetNotEmptyException"
    op = cfn.delete_stack_instances(StackSetName="fleet", Accounts=[ACCOUNT], Regions=["sa-east-1", "eu-west-3"],
                                    RetainStacks=False)
    assert done(cfn, "fleet", op["OperationId"]) == "SUCCEEDED"
    assert queues(mcle, "sa-east-1") == [] and queues(mcle, "eu-west-3") == []
    assert cfn.list_stack_instances(StackSetName="fleet")["Summaries"] == []
    cfn.delete_stack_set(StackSetName="fleet")
    assert code(cfn.describe_stack_set, StackSetName="fleet") == "StackSetNotFoundException"
    assert cfn.list_stack_sets(Status="DELETED")["Summaries"][0]["StackSetName"] == "fleet"


def test_failed_instances_are_reported(mcle):
    cfn = client(mcle, "cloudformation", region="us-west-2")
    cfn.create_stack_set(StackSetName="broken", TemplateBody=BROKEN, Capabilities=["CAPABILITY_IAM"])
    op = cfn.create_stack_instances(StackSetName="broken", Accounts=[OTHER], Regions=["us-west-2"])
    assert done(cfn, "broken", op["OperationId"]) == "FAILED"
    result = cfn.list_stack_set_operation_results(StackSetName="broken",
                                                  OperationId=op["OperationId"])["Summaries"][0]
    assert result["Status"] == "FAILED" and result["StatusReason"]
    instance = cfn.list_stack_instances(StackSetName="broken")["Summaries"][0]
    assert instance["Status"] == "OUTDATED"
    assert code(cfn.create_stack_set, StackSetName="managed", TemplateBody=BROKEN,
                PermissionModel="SERVICE_MANAGED") == "ValidationError"


def test_type_registry(mcle):
    cfn = client(mcle, "cloudformation")
    args = {"Type": "RESOURCE", "TypeName": "Acme::App::Thing", "SchemaHandlerPackage": "s3://b/thing.zip"}
    token = cfn.register_type(**args)["RegistrationToken"]
    registration = cfn.describe_type_registration(RegistrationToken=token)
    assert registration["ProgressStatus"] == "COMPLETE"
    cfn.register_type(**args)
    name = {"Type": "RESOURCE", "TypeName": "Acme::App::Thing"}
    assert cfn.describe_type(**name)["DefaultVersionId"] == "00000001"
    assert len(cfn.list_type_versions(**name)["TypeVersionSummaries"]) == 2
    assert token in cfn.list_type_registrations(RegistrationStatusFilter="COMPLETE",
                                                **name)["RegistrationTokenList"]
    assert cfn.list_types(Visibility="PRIVATE")["TypeSummaries"][0]["TypeName"] == "Acme::App::Thing"
    cfn.set_type_default_version(VersionId="00000002", **name)
    assert code(cfn.deregister_type, VersionId="00000002", **name) == "CFNRegistryException"
    cfn.deregister_type(VersionId="00000001", **name)
    cfn.deregister_type(**name)
    assert code(cfn.describe_type, **name) == "TypeNotFoundException"
