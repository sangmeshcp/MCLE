# verifies(L2): aws/batch: CreateComputeEnvironment, DescribeComputeEnvironments, UpdateComputeEnvironment, DeleteComputeEnvironment
# verifies(L2): aws/batch: CreateJobQueue, DescribeJobQueues, UpdateJobQueue, DeleteJobQueue, RegisterJobDefinition
# verifies(L2): aws/batch: CreateSchedulingPolicy, DescribeSchedulingPolicies, ListSchedulingPolicies, UpdateSchedulingPolicy
# verifies(L2): aws/batch: DeleteSchedulingPolicy, DescribeJobDefinitions, DeregisterJobDefinition, SubmitJob, DescribeJobs
# verifies(L2): aws/batch: ListJobs, CancelJob, TerminateJob, TagResource, UntagResource, ListTagsForResource
"""Batch over boto3; jobs run over the stand-in container CLI, so what is checked is what MCLE
asks of the engine and what the API reports."""
import pytest
from botocore.exceptions import ClientError

from compute_fake import emulator, linux, until
from conftest import start
from test_aws_iam_resources import allowed, client, user

ACCOUNT = "000000000000"
ROLE = f"arn:aws:iam::{ACCOUNT}:role/job"


@pytest.fixture
def engine(tmp_path):
    yield from emulator(tmp_path)


def environment(batch, name, vcpus=16, kind="EC2"):
    resources = {"type": kind, "maxvCpus": vcpus, "subnets": ["subnet-1"],
                 "securityGroupIds": ["sg-1"]}
    if kind == "EC2":
        resources.update(instanceRole="ecsInstanceRole", instanceTypes=["optimal"], minvCpus=0)
    return batch.create_compute_environment(
        computeEnvironmentName=name, type="MANAGED", computeResources=resources,
        tags={"team": "a"})["computeEnvironmentArn"]


def queue(batch, name, env, priority=1, **extra):
    return batch.create_job_queue(
        jobQueueName=name, priority=priority,
        computeEnvironmentOrder=[{"order": 1, "computeEnvironment": env}], **extra)["jobQueueArn"]


def definition(batch, name, image="exit-0", vcpus="1", **extra):
    container = {"image": image, "command": ["echo", "Ref::what"],
                 "resourceRequirements": [{"type": "VCPU", "value": vcpus},
                                          {"type": "MEMORY", "value": "128"}]}
    container.update(extra.pop("container", {}))
    return batch.register_job_definition(
        jobDefinitionName=name, type="container", containerProperties=container,
        parameters={"what": "hello"}, **extra)["jobDefinitionArn"]


def job(batch, job_id):
    return batch.describe_jobs(jobs=[job_id])["jobs"][0]


def finished(batch, job_id):
    return until(lambda: (j := job(batch, job_id))["status"] in ("SUCCEEDED", "FAILED") and j,
                 f"job {job_id} to finish")


def code(error):
    return error.value.response["Error"]["Code"]


def test_resources(mcle):
    batch = client(mcle, "batch")
    env = environment(batch, "ce")
    with pytest.raises(ClientError) as e:
        environment(batch, "ce")
    assert code(e) == "ClientException"
    described = batch.describe_compute_environments(computeEnvironments=[env])
    assert described["computeEnvironments"][0]["status"] == "VALID"

    policy = batch.create_scheduling_policy(name="fair", fairsharePolicy={
        "shareDistribution": [{"shareIdentifier": "a", "weightFactor": 0.5}]})["arn"]
    batch.update_scheduling_policy(arn=policy, fairsharePolicy={"shareDecaySeconds": 60})
    assert batch.list_scheduling_policies()["schedulingPolicies"] == [{"arn": policy}]
    found = batch.describe_scheduling_policies(arns=[policy])["schedulingPolicies"][0]
    assert found["fairsharePolicy"]["shareDecaySeconds"] == 60

    q = queue(batch, "q", env, schedulingPolicyArn=policy)
    batch.update_job_queue(jobQueue="q", priority=7)
    assert batch.describe_job_queues(jobQueues=["q"])["jobQueues"][0]["priority"] == 7

    first = definition(batch, "def")
    second = definition(batch, "def")
    assert second.endswith("def:2")
    batch.deregister_job_definition(jobDefinition=first)
    active = batch.describe_job_definitions(jobDefinitionName="def", status="ACTIVE")
    assert [d["revision"] for d in active["jobDefinitions"]] == [2]
    page = batch.describe_job_definitions(maxResults=1)
    assert len(page["jobDefinitions"]) == 1 and page["nextToken"]
    with pytest.raises(ClientError) as e:
        definition(batch, "bad", container={"privileged": True})
    assert "privileged" in e.value.response["Error"]["Message"]

    batch.tag_resource(resourceArn=q, tags={"k": "v", "l": "w"})
    batch.untag_resource(resourceArn=q, tagKeys=["l"])
    assert batch.list_tags_for_resource(resourceArn=q)["tags"] == {"k": "v"}

    for delete, named in [(batch.delete_job_queue, {"jobQueue": "q"}),
                          (batch.delete_compute_environment, {"computeEnvironment": "ce"})]:
        with pytest.raises(ClientError) as e:
            delete(**named)
        assert "DISABLED" in e.value.response["Error"]["Message"]
    batch.update_job_queue(jobQueue="q", state="DISABLED")
    batch.delete_job_queue(jobQueue="q")
    batch.delete_scheduling_policy(arn=policy)
    batch.update_compute_environment(computeEnvironment="ce", state="DISABLED")
    batch.delete_compute_environment(computeEnvironment="ce")
    assert batch.describe_compute_environments()["computeEnvironments"] == []


def test_a_job_needs_a_container_runtime(mcle):
    batch = client(mcle, "batch")
    queue(batch, "q", environment(batch, "ce"))
    definition(batch, "def")
    with pytest.raises(ClientError) as e:
        batch.submit_job(jobName="j", jobQueue="q", jobDefinition="def")
    assert "--sidecars" in e.value.response["Error"]["Message"]


@linux
def test_jobs_run_retry_and_write_logs(engine):
    batch = client(engine.url, "batch")
    queue(batch, "q", environment(batch, "ce"))
    definition(batch, "ok", container={"jobRoleArn": ROLE})
    definition(batch, "bad", image="exit-3")

    done = finished(batch, batch.submit_job(
        jobName="j", jobQueue="q", jobDefinition="ok", parameters={"what": "bye"})["jobId"])
    assert done["status"] == "SUCCEEDED", done
    assert done["container"]["command"] == ["echo", "bye"]
    assert done["container"]["exitCode"] == 0
    stream = done["container"]["logStreamName"]
    logs = client(engine.url, "logs")
    until(lambda: logs.get_log_events(logGroupName="/aws/batch/job", logStreamName=stream)["events"],
          "the job's log")

    failed = finished(batch, batch.submit_job(
        jobName="f", jobQueue="q", jobDefinition="bad", retryStrategy={"attempts": 2})["jobId"])
    assert failed["status"] == "FAILED"
    assert [a["container"]["exitCode"] for a in failed["attempts"]] == [3, 3]
    assert failed["statusReason"] == "Essential container in task exited"

    names = [s["jobName"] for s in batch.list_jobs(jobQueue="q", jobStatus="FAILED")["jobSummaryList"]]
    assert names == ["f"]
    by_name = batch.list_jobs(jobQueue="q", filters=[{"name": "JOB_NAME", "values": ["j*"]}])
    assert [s["status"] for s in by_name["jobSummaryList"]] == ["SUCCEEDED"]


@linux
def test_dependencies_arrays_capacity_and_stopping(tmp_path):
    for mcle in emulator(tmp_path, {"FAKE_DELAY": "1"}):
        batch = client(mcle.url, "batch")
        queue(batch, "q", environment(batch, "ce", vcpus=1))
        definition(batch, "def")
        definition(batch, "long", image="forever")

        def submit(name, what="def", **extra):
            return batch.submit_job(jobName=name, jobQueue="q", jobDefinition=what, **extra)["jobId"]

        first = submit("first", "long")
        until(lambda: job(batch, first)["status"] == "RUNNING", "the first job")
        second = submit("second", "long")
        after = submit("after", dependsOn=[{"jobId": second}])
        # The environment has one vCPU and the first job holds it.
        assert job(batch, second)["status"] == "RUNNABLE"
        assert job(batch, after)["status"] == "PENDING"
        batch.cancel_job(jobId=first, reason="too late")
        assert job(batch, first)["status"] == "RUNNING"
        batch.cancel_job(jobId=second, reason="not wanted")
        assert job(batch, second)["status"] == "FAILED"
        assert finished(batch, after)["statusReason"] == "Dependent Job failed"
        batch.terminate_job(jobId=first, reason="enough")
        stopped = finished(batch, first)
        assert stopped["status"] == "FAILED" and stopped["statusReason"] == "enough"

        array = submit("array", arrayProperties={"size": 2})
        done = finished(batch, array)
        assert done["status"] == "SUCCEEDED", done
        assert done["arrayProperties"]["statusSummary"]["SUCCEEDED"] == 2
        children = batch.list_jobs(arrayJobId=array, jobStatus="SUCCEEDED")["jobSummaryList"]
        assert [c["arrayProperties"]["index"] for c in children] == [0, 1]


@pytest.fixture
def enforced():
    yield from start({"MCLE_IAM": "enforce"})


def test_registering_a_definition_needs_pass_role(enforced):
    actions = ["batch:RegisterJobDefinition"]
    for extra, ok in [((), False), ([{"Effect": "Allow", "Action": "iam:PassRole", "Resource": ROLE}], True)]:
        batch = client(enforced, "batch", **user(enforced, actions, "*", extra=extra))
        assert allowed(lambda: definition(batch, "d", container={"jobRoleArn": ROLE})) is ok


# verifies(L2): aws/batch: CreateConsumableResource, DescribeConsumableResource, ListConsumableResources
# verifies(L2): aws/batch: UpdateConsumableResource, DeleteConsumableResource, ListJobsByConsumableResource
# verifies(L2): aws/batch: CancelJobs, TerminateJobs
def test_consumable_resources_hold_jobs_and_bulk_stops(tmp_path):
    for mcle in emulator(tmp_path, {"FAKE_DELAY": "1"}):
        batch = client(mcle.url, "batch")
        queue(batch, "q", environment(batch, "ce", vcpus=16))
        licence = batch.create_consumable_resource(consumableResourceName="licence", totalQuantity=1,
                                                   tags={"a": "1"})["consumableResourceArn"]
        batch.create_consumable_resource(consumableResourceName="tokens", totalQuantity=5,
                                         resourceType="NON_REPLENISHABLE")
        with pytest.raises(ClientError) as e:
            batch.create_consumable_resource(consumableResourceName="licence")
        assert code(e) == "ClientException"
        assert batch.list_tags_for_resource(resourceArn=licence)["tags"] == {"a": "1"}

        def needs(**quantities):
            return {"consumableResourceList": [{"consumableResource": k, "quantity": v}
                                               for k, v in quantities.items()]}

        definition(batch, "def", image="forever", consumableResourceProperties=needs(licence=1))

        def submit(name, **extra):
            return batch.submit_job(jobName=name, jobQueue="q", jobDefinition="def", **extra)["jobId"]

        first = submit("first")
        until(lambda: job(batch, first)["status"] == "RUNNING", "the first job")
        second = submit("second")
        assert job(batch, second)["status"] == "RUNNABLE"
        held = batch.describe_consumable_resource(consumableResource="licence")
        assert held["inUseQuantity"] == 1 and held["availableQuantity"] == 0
        listed = batch.list_jobs_by_consumable_resource(consumableResource=licence)["jobs"]
        assert sorted(j["jobName"] for j in listed) == ["first", "second"] and listed[0]["quantity"] == 1

        assert batch.update_consumable_resource(consumableResource="licence", operation="ADD", quantity=1,
                                                clientToken="one")["totalQuantity"] == 2
        assert batch.update_consumable_resource(consumableResource="licence", operation="ADD", quantity=1,
                                                clientToken="one")["totalQuantity"] == 2
        until(lambda: job(batch, second)["status"] == "RUNNING", "the second job")

        spender = submit("spender", consumableResourcePropertiesOverride=needs(tokens=5))
        until(lambda: job(batch, spender)["status"] == "RUNNING", "the spender")
        assert batch.describe_consumable_resource(consumableResource="tokens")["inUseQuantity"] == 5

        out = batch.terminate_jobs(jobs=[first, second, spender, "missing"], reason="done")
        assert out["successful"] == [first, second, spender]
        assert [x["job"] for x in out["errors"]] == ["missing"]
        finished(batch, spender)
        # A used-up resource stays used.
        assert batch.describe_consumable_resource(consumableResource="tokens")["availableQuantity"] == 0
        waiting = submit("waiting", consumableResourcePropertiesOverride=needs(tokens=1))
        assert batch.cancel_jobs(jobs=[waiting], reason="never")["successful"] == [waiting]
        assert job(batch, waiting)["status"] == "FAILED"
        names = [r["consumableResourceName"] for r in batch.list_consumable_resources(
            filters=[{"name": "CONSUMABLE_RESOURCE_NAME", "values": ["lic*"]}])["consumableResources"]]
        assert names == ["licence"]
        batch.delete_consumable_resource(consumableResource="tokens")
        with pytest.raises(ClientError) as e:
            batch.describe_consumable_resource(consumableResource="tokens")
        assert code(e) == "ClientException"
