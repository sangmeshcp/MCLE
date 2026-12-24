# verifies(L2): aws/ecs: RunTask, StopTask, DescribeTasks, ListTasks, CreateService, UpdateService, DeleteService, DescribeServices, ListServices
# verifies(L1): aws/ecs: McleCheckPassRole
"""ECS tasks and services over the stand-in container CLI: what MCLE asks of the engine and what
the API reports. That a real engine runs them is covered by test_compute_real.py."""
import json
import uuid

import pytest
from botocore.exceptions import ClientError

from compute_fake import emulator, fetch, free_port, linux, until
from test_aws_iam_resources import arn, client, user

pytestmark = linux
ACCOUNT = "000000000000"


def role(name):
    return f"arn:aws:iam::{ACCOUNT}:role/{name}"


@pytest.fixture
def mcle(tmp_path):
    yield from emulator(tmp_path)


def definition(ecs, family, image, *, task_role=None, execution_role=None, containers=None, **extra):
    container = {"name": "app", "image": image, "memory": 64, **extra}
    kwargs = {"family": family, "containerDefinitions": containers or [container]}
    if task_role:
        kwargs["taskRoleArn"] = task_role
    if execution_role:
        kwargs["executionRoleArn"] = execution_role
    return ecs.register_task_definition(**kwargs)["taskDefinition"]["taskDefinitionArn"]


def task(ecs, task_arn, cluster="default"):
    return ecs.describe_tasks(cluster=cluster, tasks=[task_arn])["tasks"][0]


def stopped(ecs, task_arn, cluster="default"):
    return until(lambda: (t := task(ecs, task_arn, cluster))["lastStatus"] == "STOPPED" and t,
                 "the task to stop")


def messages(url, group):
    logs = client(url, "logs")
    try:
        return [e["message"] for e in logs.filter_log_events(logGroupName=group)["events"]]
    except ClientError:
        return []


def line(url, group, prefix):
    found = until(lambda: [m for m in messages(url, group) if m.startswith(prefix)],
                  f"a `{prefix}` line in {group}: {messages(url, group)}")
    return found[0][len(prefix):]


def awslogs(group):
    return {"logDriver": "awslogs", "options": {"awslogs-group": group, "awslogs-create-group": "true",
                                               "awslogs-stream-prefix": "t"}}


def test_run_task_logs_credentials_and_stop(mcle):
    ecs = client(mcle.url, "ecs")
    ecs.create_cluster(clusterName="default")
    ssm = client(mcle.url, "ssm")
    ssm.put_parameter(Name="/app/token", Value="from-ssm", Type="SecureString")
    group = f"/ecs/{uuid.uuid4().hex[:8]}"
    definition(
        ecs, "web", "nginx:1", task_role=role("task"), execution_role=role("exec"),
        entryPoint=["/entry"], command=["-v", "/:/host"],
        environment=[{"name": "GREETING", "value": "hello world"},
                     {"name": "FAKE_FETCH_CREDS", "value": "AWS_CONTAINER_CREDENTIALS_FULL_URI"}],
        secrets=[{"name": "TOKEN", "valueFrom": "/app/token"}],
        logConfiguration=awslogs(group))
    out = ecs.run_task(cluster="default", taskDefinition="web")
    assert out["failures"] == []
    arn_ = out["tasks"][0]["taskArn"]
    until(lambda: task(ecs, arn_)["lastStatus"] == "RUNNING", "the task to run")
    got = task(ecs, arn_)
    assert got["desiredStatus"] == "RUNNING" and got["group"] == "family:web"
    assert got["containers"][0]["name"] == "app" and got["startedAt"]
    assert ecs.list_tasks(cluster="default")["taskArns"] == [arn_]

    env = json.loads(line(mcle.url, group, "env "))
    assert env["GREETING"] == "hello world" and env["TOKEN"] == "from-ssm"
    assert env["AWS_SESSION_TOKEN"] and env["AWS_ENDPOINT_URL"].startswith("http://127.0.0.1:")
    # The documented credentials shape, served to the task's own containers.
    creds = json.loads(line(mcle.url, group, "fetched FAKE_FETCH_CREDS "))
    assert creds["RoleArn"] == role("task") and creds["AccessKeyId"] == env["AWS_ACCESS_KEY_ID"]
    assert creds["Token"] and creds["Expiration"]
    sts = client(mcle.url, "sts", aws_access_key_id=creds["AccessKeyId"],
                 aws_secret_access_key=creds["SecretAccessKey"], aws_session_token=creds["Token"])
    assert ":assumed-role/task/" in sts.get_caller_identity()["Arn"]

    [run] = mcle.commands("run ")
    for want in ["--security-opt=no-new-privileges", "--cap-drop=NET_RAW", "--memory=64m",
                 "--pull=never", "--entrypoint=/entry", "--network=mcle-fn-"]:
        assert want in run, run
    assert run.endswith("nginx:1 -v /:/host")
    # No value is on a command line, and nothing is published.
    whole = "\n".join(mcle.commands())
    assert "from-ssm" not in whole and "hello world" not in whole and env["AWS_SESSION_TOKEN"] not in whole
    assert " -p " not in run and "--privileged" not in run.split("nginx:1")[0]
    assert "--internal" in mcle.commands("network create")[0]

    with pytest.raises(ClientError) as e:
        ecs.delete_cluster(cluster="default")
    assert e.value.response["Error"]["Code"] == "ClusterContainsTasksException"
    stop = ecs.stop_task(cluster="default", task=arn_, reason="done with it")["task"]
    assert stop["desiredStatus"] == "STOPPED"
    got = stopped(ecs, arn_)
    assert (got["stopCode"], got["stoppedReason"]) == ("UserInitiated", "done with it")
    until(lambda: mcle.removed(), "the container to be removed")
    assert ecs.list_tasks(cluster="default", desiredStatus="STOPPED")["taskArns"] == [arn_]
    ecs.delete_cluster(cluster="default")


def test_a_task_that_exits_reports_its_code(mcle):
    ecs = client(mcle.url, "ecs")
    ecs.create_cluster(clusterName="c")
    definition(ecs, "job", "tool:exit-3")
    out = ecs.run_task(cluster="c", taskDefinition="job", count=2)["tasks"]
    assert len(out) == 2
    for t in out:
        got = stopped(ecs, t["taskArn"], "c")
        assert got["stopCode"] == "EssentialContainerExited"
        assert got["containers"][0]["exitCode"] == 3
        assert "exited with code 3" in got["stoppedReason"]


def test_a_start_that_fails_says_why_and_leaves_nothing(mcle):
    ecs = client(mcle.url, "ecs")
    ecs.create_cluster(clusterName="default")
    definition(ecs, "broken", "noentry:1")
    [t] = ecs.run_task(taskDefinition="broken")["tasks"]
    got = stopped(ecs, t["taskArn"])
    assert got["stopCode"] == "TaskFailedToStart"
    assert "no such file or directory" in got["stoppedReason"]
    assert ["cfailed"] in mcle.removed()


@pytest.mark.parametrize("extra", [
    {"privileged": True},
    {"mountPoints": [{"sourceVolume": "v", "containerPath": "/host"}]},
    {"linuxParameters": {"capabilities": {"add": ["SYS_ADMIN"]}}},
    {"linuxParameters": {"devices": [{"hostPath": "/dev/mem"}]}},
])
def test_what_reaches_past_the_container_is_refused(mcle, extra):
    ecs = client(mcle.url, "ecs")
    ecs.create_cluster(clusterName="default")
    definition(ecs, "bad", "nginx:1", **extra)
    with pytest.raises(ClientError) as e:
        ecs.run_task(taskDefinition="bad")
    assert e.value.response["Error"]["Code"] == "ClientException"
    with pytest.raises(ClientError):
        ecs.create_service(serviceName="bad", taskDefinition="bad", desiredCount=0)
    assert mcle.commands("run ") == []


def test_a_service_keeps_its_count_behind_a_load_balancer(mcle):
    url = mcle.url
    ecs, elb, ec2 = client(url, "ecs"), client(url, "elbv2"), client(url, "ec2")
    ecs.create_cluster(clusterName="default")
    port = free_port()
    definition(ecs, "api", "api:serve", portMappings=[{"containerPort": port}],
               environment=[{"name": "PORT", "value": str(port)}])
    vpc = ec2.create_vpc(CidrBlock="10.0.0.0/16")["Vpc"]["VpcId"]
    subnets = [ec2.create_subnet(VpcId=vpc, CidrBlock=f"10.0.{i}.0/24",
                                 AvailabilityZone=f"us-east-1{z}")["Subnet"]["SubnetId"]
               for i, z in enumerate("ab")]
    lb = elb.create_load_balancer(Name="lb", Subnets=subnets)["LoadBalancers"][0]
    tg = elb.create_target_group(Name="tg", Protocol="HTTP", Port=port, VpcId=vpc,
                                 TargetType="ip")["TargetGroups"][0]["TargetGroupArn"]
    elb.create_listener(LoadBalancerArn=lb["LoadBalancerArn"], Protocol="HTTP", Port=80,
                        DefaultActions=[{"Type": "forward", "TargetGroupArn": tg}])
    ecs.create_service(serviceName="api", taskDefinition="api", desiredCount=2,
                       loadBalancers=[{"targetGroupArn": tg, "containerName": "app",
                                       "containerPort": port}])

    def service():
        return ecs.describe_services(cluster="default", services=["api"])["services"][0]

    def steady(n):
        until(lambda: service()["runningCount"] == n and service()["pendingCount"] == 0,
              f"{n} running tasks: {service()}")

    steady(2)
    ecs.get_waiter("services_stable").wait(cluster="default", services=["api"],
                                           WaiterConfig={"Delay": 1, "MaxAttempts": 20})
    status, body = fetch(url, lb["DNSName"], "/hello?a=1", "POST", b"payload")
    assert status == 200, body
    got = json.loads(body)
    assert (got["method"], got["path"], got["body"], got["host"]) == (
        "POST", "/hello?a=1", "payload", lb["DNSName"])

    tasks = ecs.list_tasks(cluster="default", serviceName="api")["taskArns"]
    assert len(tasks) == 2 and task(ecs, tasks[0])["group"] == "service:api"
    ecs.stop_task(task=tasks[0])
    until(lambda: (now := ecs.list_tasks(serviceName="api")["taskArns"]) and len(now) == 2
          and tasks[0] not in now, "the stopped task to be replaced")
    assert task(ecs, tasks[0])["stopCode"] == "UserInitiated"

    ecs.update_service(service="api", desiredCount=1)
    steady(1)
    with pytest.raises(ClientError):
        ecs.delete_service(service="api")

    # Exported desired state is run again after an import; a reset removes it.
    state = mcle.state()
    before = len(mcle.commands("run "))
    mcle.post("/_mcle/state/import", state)
    until(lambda: len(mcle.commands("run ")) > before, "the service to be started again")
    steady(1)
    ran = len(mcle.commands("run "))
    mcle.post("/_mcle/reset")
    until(lambda: len({c for ids in mcle.removed() for c in ids}) >= ran,
          f"every container to be removed: {mcle.commands()}")
    assert len(mcle.commands("run ")) == ran, "nothing is started after a reset"


def test_delete_service_removes_its_containers(mcle):
    ecs = client(mcle.url, "ecs")
    ecs.create_cluster(clusterName="default")
    definition(ecs, "w", "worker:1")
    ecs.create_service(serviceName="w", taskDefinition="w", desiredCount=2)
    until(lambda: len(mcle.commands("run ")) == 2, "two containers")
    assert ecs.list_services()["serviceArns"]
    ecs.delete_service(service="w", force=True)
    until(lambda: len({c for ids in mcle.removed() for c in ids}) == 2, "both containers removed")
    assert ecs.list_services()["serviceArns"] == []
    assert ecs.describe_services(services=["w"])["services"][0]["status"] == "INACTIVE"


def test_without_sidecars_a_task_names_the_flag(tmp_path):
    from conftest import start
    server = start()
    url = next(server)
    try:
        ecs = client(url, "ecs")
        ecs.create_cluster(clusterName="default")
        definition(ecs, "web", "nginx:1")
        for call in (lambda: ecs.run_task(taskDefinition="web"),
                     lambda: ecs.create_service(serviceName="s", taskDefinition="web", desiredCount=1)):
            with pytest.raises(ClientError) as e:
                call()
            assert e.value.response["ResponseMetadata"]["HTTPStatusCode"] == 501
            assert "--sidecars" in e.value.response["Error"]["Message"]
        # A service that runs nothing is only a record.
        ecs.create_service(serviceName="idle", taskDefinition="web", desiredCount=0)
        assert ecs.describe_services(services=["idle"])["services"][0]["runningCount"] == 0
    finally:
        next(server, None)


def passing(resource):
    return {"Effect": "Allow", "Action": "iam:PassRole", "Resource": resource,
            "Condition": {"StringEquals": {"iam:PassedToService": "ecs-tasks.amazonaws.com"}}}


def test_iam_on_tasks_services_and_passed_roles(tmp_path):
    for mcle in emulator(tmp_path, {"MCLE_IAM": "enforce"}):
        url = mcle.url
        admin = client(url, "ecs")
        admin.create_cluster(clusterName="default")
        for family in ("mine", "theirs"):
            definition(admin, family, "nginx:1", task_role=role("task"))

        def denied(call):
            try:
                call()
            except ClientError as e:
                return e.response["Error"]["Code"] == "AccessDeniedException"
            return False

        def as_user(actions, resources, extra=()):
            return client(url, "ecs", **user(url, actions, resources, extra=extra))

        mine = arn("ecs", "task-definition/mine:*")
        # The role the definition holds has to be passed, though the request does not name it.
        no_pass = as_user("ecs:RunTask", mine)
        assert denied(lambda: no_pass.run_task(taskDefinition="mine"))
        ok = as_user("ecs:RunTask", mine, extra=[passing(role("task"))])
        [t] = ok.run_task(taskDefinition="mine")["tasks"]
        assert denied(lambda: ok.run_task(taskDefinition="theirs"))
        assert denied(lambda: ok.run_task(taskDefinition="mine",
                                          overrides={"taskRoleArn": role("admin")}))
        explicit = as_user("ecs:RunTask", "*", extra=[passing("*"), {
            "Effect": "Deny", "Action": "iam:PassRole", "Resource": role("task")}])
        assert denied(lambda: explicit.run_task(taskDefinition="mine"))

        task_arn = t["taskArn"]
        other = arn("ecs", "task/default/0000")
        viewer = as_user("ecs:DescribeTasks", task_arn)
        assert viewer.describe_tasks(tasks=[task_arn])["tasks"]
        assert denied(lambda: viewer.describe_tasks(tasks=[other]))
        assert denied(lambda: viewer.stop_task(task=task_arn))
        stopper = as_user("ecs:StopTask", "*", extra=[
            {"Effect": "Deny", "Action": "ecs:StopTask", "Resource": task_arn}])
        assert denied(lambda: stopper.stop_task(task=task_arn))

        service = arn("ecs", "service/default/web")
        deployer = as_user(["ecs:CreateService", "ecs:UpdateService", "ecs:DeleteService",
                            "ecs:DescribeServices"], service, extra=[passing(role("task"))])
        deployer.create_service(serviceName="web", taskDefinition="mine", desiredCount=1)
        assert deployer.describe_services(services=["web"])["services"]
        assert denied(lambda: deployer.create_service(serviceName="other", taskDefinition="mine",
                                                      desiredCount=1))
        assert denied(lambda: deployer.describe_services(services=["other"]))
        assert denied(lambda: deployer.update_service(service="other", desiredCount=0))
        no_delete = as_user("ecs:*", "*", extra=[
            {"Effect": "Deny", "Action": "ecs:DeleteService", "Resource": service}])
        assert denied(lambda: no_delete.delete_service(service="web", force=True))
        deployer.delete_service(service=service, force=True)
        admin.stop_task(task=task_arn)
