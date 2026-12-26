"""Container workloads of every cloud on a real container engine (the `sidecars` CI job sets
MCLE_TEST_SIDECARS). Every failure message carries the CLI's stderr and the containers' logs."""
import json
import os
import subprocess
import uuid

import pytest

from compute_fake import fetch, until
from conftest import start

REAL = os.environ.get("MCLE_TEST_SIDECARS")
pytestmark = pytest.mark.skipif(not REAL, reason="set MCLE_TEST_SIDECARS=docker or podman")
IMAGE = "public.ecr.aws/docker/library/python:3.13-alpine"
SERVE = ["python3", "-m", "http.server", "8080"]
SAY = ["python3", "-c", "print('workload-ran', flush=True)"]
LABELLED = ["ps", "-aq", "--filter", "label=mcle.sidecar=1"]


def cli(*args):
    out = subprocess.run([REAL, *args], capture_output=True, text=True)
    return out.stdout + (f"\n[{REAL} {args[0]} failed] {out.stderr}" if out.returncode else "")


def diagnose():
    found = [f"--- {c}: {cli('inspect', '-f', '{{json .State}} {{json .Config.Cmd}}', c)}{cli('logs', c)}"
             for c in cli(*LABELLED).split()]
    return "\n".join([cli("ps", "-a"), cli("network", "ls"), *found])


def wait(check, what, seconds=180):
    seen = []

    def once():
        try:
            got = check()
        except Exception as e:  # reported with the engine's view below
            seen.append(repr(e))
            return None
        seen.append(repr(got))
        return got

    try:
        return until(once, what, seconds)
    except AssertionError:
        raise AssertionError(f"timed out waiting for {what}; last: {seen[-1:]}\n{diagnose()}") from None


@pytest.fixture(scope="module")
def mcle():
    server = start({"MCLE_SIDECARS": REAL, "MCLE_SIDECAR_TIMEOUT": "120"})
    url = next(server)
    yield url
    next(server, None)
    assert cli(*LABELLED).strip() == "", f"containers were left behind\n{diagnose()}"
    assert cli("network", "ls", "-q", "--filter", "label=mcle.sidecar=1").strip() == ""


def answers(mcle, host):
    wait(lambda: fetch(mcle, host)[0] == 200 or None, f"{host} to answer")


def test_ecs_task_logs_and_credentials_and_service_behind_a_load_balancer(mcle):
    from test_aws_iam_resources import client
    from test_compute_ecs import awslogs, definition, messages, role

    ecs, elb, ec2 = client(mcle, "ecs"), client(mcle, "elbv2"), client(mcle, "ec2")
    ecs.create_cluster(clusterName="default")
    script = ("import os,socket,urllib.request as u\n"
              "print('creds', u.urlopen(os.environ['AWS_CONTAINER_CREDENTIALS_FULL_URI']).read().decode(), flush=True)\n"
              "try:\n socket.create_connection(('1.1.1.1', 443), timeout=3); print('internet yes', flush=True)\n"
              "except OSError: print('internet no', flush=True)\n")
    definition(ecs, "once", IMAGE, task_role=role("task"), execution_role=role("exec"),
               command=["python3", "-c", script], logConfiguration=awslogs("/real"))
    arn = ecs.run_task(taskDefinition="once")["tasks"][0]["taskArn"]
    task = lambda: ecs.describe_tasks(tasks=[arn])["tasks"][0]
    done = wait(lambda: (t := task())["lastStatus"] == "STOPPED" and t, "the task to stop")
    assert done["containers"][0].get("exitCode") == 0, f"{done}\n{messages(mcle, '/real')}\n{diagnose()}"
    lines = wait(lambda: len(m := messages(mcle, "/real")) >= 2 and m, "the task's log")
    assert any(m.startswith("creds ") and role("task") in m for m in lines), lines
    assert "internet no" in lines, lines

    definition(ecs, "web", IMAGE, command=SERVE, portMappings=[{"containerPort": 8080}])
    vpc = ec2.create_vpc(CidrBlock="10.0.0.0/16")["Vpc"]["VpcId"]
    subnets = [ec2.create_subnet(VpcId=vpc, CidrBlock=f"10.0.{i}.0/24", AvailabilityZone=f"us-east-1{z}")
               ["Subnet"]["SubnetId"] for i, z in enumerate("ab")]
    lb = elb.create_load_balancer(Name="real", Subnets=subnets)["LoadBalancers"][0]
    tg = elb.create_target_group(Name="real", Protocol="HTTP", Port=8080, VpcId=vpc,
                                 TargetType="ip")["TargetGroups"][0]["TargetGroupArn"]
    elb.create_listener(LoadBalancerArn=lb["LoadBalancerArn"], Protocol="HTTP", Port=80,
                        DefaultActions=[{"Type": "forward", "TargetGroupArn": tg}])
    ecs.create_service(serviceName="web", taskDefinition="web", desiredCount=2,
                       loadBalancers=[{"targetGroupArn": tg, "containerName": "app", "containerPort": 8080}])
    answers(mcle, lb["DNSName"])
    ecs.delete_service(service="web", force=True)


def test_cloud_run_service_and_job(mcle):
    import urllib.parse

    from test_compute_run import body, parent, run_api

    api, where = run_api(mcle), parent()
    made = api.services().create(parent=where, serviceId="web", body=body(
        IMAGE, command=SERVE, ports=[{"containerPort": 8080}])).execute()["response"]
    answers(mcle, urllib.parse.urlparse(made["uri"]).netloc)
    api.services().delete(name=f"{where}/services/web").execute()

    api.jobs().create(parent=where, jobId="say", body={"template": {"template": body(
        IMAGE, command=SAY)["template"]}}).execute()
    name = api.jobs().run(name=f"{where}/jobs/say", body={}).execute()["response"]["name"]
    done = wait(lambda: (e := api.jobs().executions().get(name=name).execute()).get("completionTime") and e,
                "the execution to finish")
    assert done["succeededCount"] == 1, f"{done}\n{diagnose()}"


def test_azure_container_app_and_container_group(mcle):
    from test_compute_aci import action, client, group, logs, put as put_group
    from test_compute_containerapps import app, put, setup

    apps = setup(mcle)
    body = app(8080, image=IMAGE, extra={"command": SERVE})
    host = put(apps, "web", body).configuration.ingress.fqdn
    answers(mcle, host)
    apps.container_apps.begin_delete("rg-ca", "web").result()

    groups, label = client(mcle), f"g{uuid.uuid4().hex[:8]}"
    made = put_group(groups, "web", group(IMAGE, port=8080, label=label, container={"command": SERVE}))
    answers(mcle, made.properties["ipAddress"]["fqdn"])
    put_group(groups, "say", group(IMAGE, policy="Never", container={"command": SAY}))
    wait(lambda: "workload-ran" in logs(mcle, "say") or None, "the group's log")
    for name in ("web", "say"):
        action(mcle, name, "stop")


def test_code_engine_app_and_job_run(mcle):
    import urllib.parse

    from test_compute_codeengine import app, client

    ce = client(mcle)
    pid = ce.create_project(name="real").get_result()["id"]
    made = app(ce, pid, "web", image=IMAGE, image_port=8080, run_commands=SERVE)
    answers(mcle, urllib.parse.urlparse(made["endpoint"]).netloc)
    ce.create_job(project_id=pid, name="say", image_reference=IMAGE, run_commands=SAY)
    ce.create_job_run(project_id=pid, job_name="say", name="say-1")
    done = wait(lambda: (r := ce.get_job_run(project_id=pid, name="say-1").get_result())["status"]
                in ("completed", "failed") and r, "the job run")
    assert done["status"] == "completed", f"{json.dumps(done)}\n{diagnose()}"
    ce.delete_project(id=pid)


def test_oci_container_instance(mcle, tmp_path):
    from test_compute_oci import TENANCY, Tenant, client, details

    oci_client = client(Tenant(mcle, tmp_path))
    made = oci_client.create_container_instance(
        details(TENANCY, IMAGE, "NEVER", container={"command": SAY})).data
    wait(lambda: oci_client.get_container_instance(made.id).data.lifecycle_state == "INACTIVE" or None,
         "the instance to end")
    cid = made.containers[0].container_id
    wait(lambda: "workload-ran" in oci_client.retrieve_logs(cid).data.content.decode() or None, "its log")
    oci_client.delete_container_instance(made.id)
