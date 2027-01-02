# verifies(L2): aws/emr: RunJobFlow, DescribeCluster, ListClusters, TerminateJobFlows, SetTerminationProtection
# verifies(L2): aws/emr: SetVisibleToAllUsers, SetKeepJobFlowAliveWhenNoSteps, SetUnhealthyNodeReplacement, ModifyCluster
# verifies(L2): aws/emr: AddJobFlowSteps, ListSteps, DescribeStep, CancelSteps, ListInstanceGroups, AddInstanceGroups
# verifies(L2): aws/emr: ModifyInstanceGroups, ListInstanceFleets, AddInstanceFleet, ModifyInstanceFleet
# verifies(L2): aws/emr: ListBootstrapActions, AddTags, RemoveTags, CreateSecurityConfiguration
# verifies(L2): aws/emr: DescribeSecurityConfiguration, ListSecurityConfigurations, DeleteSecurityConfiguration
# verifies(L2): aws/emr: PutManagedScalingPolicy, GetManagedScalingPolicy, RemoveManagedScalingPolicy
# verifies(L2): aws/emr: PutAutoTerminationPolicy, GetAutoTerminationPolicy, RemoveAutoTerminationPolicy
# verifies(L2): aws/emr: PutBlockPublicAccessConfiguration, GetBlockPublicAccessConfiguration
"""EMR over boto3. Without sidecars clusters are records; with the stand-in container CLI what
is checked is what MCLE asks of it and what the API reports. No real Spark image runs."""
import pytest
from botocore.exceptions import ClientError

from compute_fake import emulator, linux, until
from test_aws_iam_resources import client

GROUPS = [{"InstanceRole": "MASTER", "InstanceType": "m5.xlarge", "InstanceCount": 1},
          {"InstanceRole": "CORE", "InstanceType": "m5.xlarge", "InstanceCount": 2}]


def flow(emr, name="c", keep=True, **extra):
    instances = extra.pop("Instances", {"InstanceGroups": GROUPS,
                                        "KeepJobFlowAliveWhenNoSteps": keep})
    return emr.run_job_flow(Name=name, ReleaseLabel="emr-7.5.0", Instances=instances,
                            JobFlowRole="EMR_EC2_DefaultRole", ServiceRole="EMR_DefaultRole",
                            **extra)["JobFlowId"]


def cluster(emr, cid):
    return emr.describe_cluster(ClusterId=cid)["Cluster"]


def submit(*args, name="s", action="CONTINUE"):
    return {"Name": name, "ActionOnFailure": action,
            "HadoopJarStep": {"Jar": "command-runner.jar", "Args": ["spark-submit", *args]}}


def code(error):
    return error.value.response["Error"]["Code"]


def test_cluster_records(mcle):
    emr = client(mcle, "emr")
    cid = flow(emr, "records", Tags=[{"Key": "team", "Value": "a"}],
               Steps=[submit("s3://b/x.py")],
               BootstrapActions=[{"Name": "b", "ScriptBootstrapAction": {"Path": "s3://b/b.sh"}}])
    described = cluster(emr, cid)
    assert described["Status"]["State"] == "WAITING"
    assert described["ClusterArn"].endswith(f"cluster/{cid}")
    assert described["Tags"] == [{"Key": "team", "Value": "a"}]
    step = emr.list_steps(ClusterId=cid)["Steps"][0]
    assert step["Status"]["State"] == "PENDING"
    assert "--sidecars" in step["Status"]["StateChangeReason"]["Message"]
    assert emr.list_bootstrap_actions(ClusterId=cid)["BootstrapActions"][0]["ScriptPath"] == "s3://b/b.sh"
    assert cid in [c["Id"] for c in emr.list_clusters(ClusterStates=["WAITING"])["Clusters"]]

    groups = {g["InstanceGroupType"]: g for g in emr.list_instance_groups(ClusterId=cid)["InstanceGroups"]}
    emr.modify_instance_groups(InstanceGroups=[{"InstanceGroupId": groups["CORE"]["Id"], "InstanceCount": 5}])
    added = emr.add_instance_groups(JobFlowId=cid, InstanceGroups=[
        {"InstanceRole": "TASK", "InstanceType": "m5.large", "InstanceCount": 1}])
    assert len(added["InstanceGroupIds"]) == 1
    counts = {g["InstanceGroupType"]: g["RunningInstanceCount"]
              for g in emr.list_instance_groups(ClusterId=cid)["InstanceGroups"]}
    assert counts == {"MASTER": 1, "CORE": 5, "TASK": 1}
    with pytest.raises(ClientError) as e:
        emr.modify_instance_groups(InstanceGroups=[{"InstanceGroupId": groups["MASTER"]["Id"], "InstanceCount": 2}])
    assert code(e) == "ValidationException"

    emr.add_tags(ResourceId=cid, Tags=[{"Key": "env", "Value": "t"}])
    emr.remove_tags(ResourceId=cid, TagKeys=["team"])
    assert cluster(emr, cid)["Tags"] == [{"Key": "env", "Value": "t"}]

    assert emr.modify_cluster(ClusterId=cid, StepConcurrencyLevel=3)["StepConcurrencyLevel"] == 3
    emr.set_visible_to_all_users(JobFlowIds=[cid], VisibleToAllUsers=False)
    emr.set_unhealthy_node_replacement(JobFlowIds=[cid], UnhealthyNodeReplacement=True)
    emr.set_keep_job_flow_alive_when_no_steps(JobFlowIds=[cid], KeepJobFlowAliveWhenNoSteps=True)
    emr.set_termination_protection(JobFlowIds=[cid], TerminationProtected=True)
    described = cluster(emr, cid)
    assert (described["VisibleToAllUsers"], described["UnhealthyNodeReplacement"],
            described["AutoTerminate"], described["TerminationProtected"]) == (False, True, False, True)
    with pytest.raises(ClientError) as e:
        emr.terminate_job_flows(JobFlowIds=[cid])
    assert code(e) == "ValidationException"

    emr.put_managed_scaling_policy(ClusterId=cid, ManagedScalingPolicy={"ComputeLimits": {
        "UnitType": "Instances", "MinimumCapacityUnits": 1, "MaximumCapacityUnits": 4}})
    limits = emr.get_managed_scaling_policy(ClusterId=cid)["ManagedScalingPolicy"]["ComputeLimits"]
    assert limits["MaximumCapacityUnits"] == 4
    emr.remove_managed_scaling_policy(ClusterId=cid)
    assert "ManagedScalingPolicy" not in emr.get_managed_scaling_policy(ClusterId=cid)
    emr.put_auto_termination_policy(ClusterId=cid, AutoTerminationPolicy={"IdleTimeout": 600})
    assert emr.get_auto_termination_policy(ClusterId=cid)["AutoTerminationPolicy"]["IdleTimeout"] == 600
    emr.remove_auto_termination_policy(ClusterId=cid)
    assert "AutoTerminationPolicy" not in emr.get_auto_termination_policy(ClusterId=cid)

    pending = emr.list_steps(ClusterId=cid, StepStates=["PENDING"])["Steps"][0]["Id"]
    result = emr.cancel_steps(ClusterId=cid, StepIds=[pending, "s-NOPE"])["CancelStepsInfoList"]
    assert [r["Status"] for r in result] == ["SUBMITTED", "FAILED"]
    assert emr.describe_step(ClusterId=cid, StepId=pending)["Step"]["Status"]["State"] == "CANCELLED"

    emr.set_termination_protection(JobFlowIds=[cid], TerminationProtected=False)
    emr.terminate_job_flows(JobFlowIds=[cid])
    assert cluster(emr, cid)["Status"]["State"] == "TERMINATED"
    with pytest.raises(ClientError) as e:
        emr.add_job_flow_steps(JobFlowId=cid, Steps=[submit("s3://b/x.py")])
    assert code(e) == "InvalidRequestException"
    with pytest.raises(ClientError) as e:
        cluster(emr, "j-NOPE")
    assert code(e) == "InvalidRequestException"
    # A cluster with no steps that is not kept alive is done.
    assert cluster(emr, flow(emr, "short", keep=False))["Status"]["State"] == "TERMINATED"


def test_fleets_security_and_block_public_access(mcle):
    emr = client(mcle, "emr")
    emr.create_security_configuration(Name="sec", SecurityConfiguration='{"EncryptionConfiguration": {}}')
    with pytest.raises(ClientError) as e:
        emr.create_security_configuration(Name="sec", SecurityConfiguration="{}")
    assert code(e) == "InvalidRequestException"
    with pytest.raises(ClientError):
        emr.create_security_configuration(Name="bad", SecurityConfiguration="not json")
    assert emr.describe_security_configuration(Name="sec")["SecurityConfiguration"].startswith("{")
    assert [c["Name"] for c in emr.list_security_configurations()["SecurityConfigurations"]] == ["sec"]

    cid = flow(emr, "fleets", SecurityConfiguration="sec", Instances={
        "KeepJobFlowAliveWhenNoSteps": True,
        "InstanceFleets": [{"InstanceFleetType": "MASTER", "TargetOnDemandCapacity": 1,
                            "InstanceTypeConfigs": [{"InstanceType": "m5.xlarge"}]}]})
    added = emr.add_instance_fleet(ClusterId=cid, InstanceFleet={
        "InstanceFleetType": "TASK", "TargetSpotCapacity": 2,
        "InstanceTypeConfigs": [{"InstanceType": "m5.large"}]})["InstanceFleetId"]
    emr.modify_instance_fleet(ClusterId=cid, InstanceFleet={"InstanceFleetId": added, "TargetSpotCapacity": 4})
    fleets = {f["InstanceFleetType"]: f for f in emr.list_instance_fleets(ClusterId=cid)["InstanceFleets"]}
    assert fleets["TASK"]["ProvisionedSpotCapacity"] == 4
    emr.terminate_job_flows(JobFlowIds=[cid])
    emr.delete_security_configuration(Name="sec")
    with pytest.raises(ClientError):
        emr.describe_security_configuration(Name="sec")

    default = emr.get_block_public_access_configuration()["BlockPublicAccessConfiguration"]
    assert default["BlockPublicSecurityGroupRules"]
    emr.put_block_public_access_configuration(
        BlockPublicAccessConfiguration={"BlockPublicSecurityGroupRules": False})
    assert not emr.get_block_public_access_configuration()[
        "BlockPublicAccessConfiguration"]["BlockPublicSecurityGroupRules"]


def upload(url, bucket, **objects):
    s3 = client(url, "s3")
    s3.create_bucket(Bucket=bucket)
    for key, body in objects.items():
        s3.put_object(Bucket=bucket, Key=key.replace("__", "/") + ".py", Body=body)
    return s3


def finished_step(emr, cid, sid):
    def done():
        step = emr.describe_step(ClusterId=cid, StepId=sid)["Step"]
        return step if step["Status"]["State"] not in ("PENDING", "RUNNING") else None
    return until(done, f"step {sid} to finish")


@linux
def test_spark_steps_run_in_containers(tmp_path):
    for engine in emulator(tmp_path, {"MCLE_SPARK_IMAGE": "spark-exit-0"}):
        emr = client(engine.url, "emr")
        s3 = upload(engine.url, "code", jobs__main="print(1)", jobs__lib="x = 1")
        cid = flow(emr, LogUri="s3://code/logs", Configurations=[
            {"Classification": "spark-defaults", "Properties": {"spark.x": "1"}}])
        sid = emr.add_job_flow_steps(JobFlowId=cid, Steps=[submit(
            "--deploy-mode", "cluster", "--py-files", "s3://code/jobs/lib.py",
            "s3://code/jobs/main.py", "s3://code/in", "a b; rm")])["StepIds"][0]
        step = finished_step(emr, cid, sid)
        assert step["Status"]["State"] == "COMPLETED", step
        assert cluster(emr, cid)["Status"]["State"] == "WAITING"

        run = engine.commands("run ")[0]
        for part in ("spark-exit-0", "--entrypoint=/bin/sh", "--master 'local[*]'",
                     "spark.hadoop.fs.s3a.endpoint=$AWS_ENDPOINT_URL", "--conf spark.x=1",
                     "--py-files /opt/mcle/files/", "s3://code/in a b; rm", ":/opt/mcle/files:ro"):
            assert part in run, (part, run)
        assert "--deploy-mode cluster" not in run
        env = [c["env"] for c in engine.calls() if "env" in c][0]
        assert env["AWS_ACCESS_KEY_ID"].startswith("ASIA") and env["AWS_SESSION_TOKEN"]
        assert env["AWS_ACCESS_KEY_ID"] not in run
        log = s3.get_object(Bucket="code", Key=f"logs/{cid}/steps/{sid}/stderr")["Body"].read()
        assert b"started spark-exit-0" in log


@linux
def test_failed_and_unsupported_steps(tmp_path):
    for engine in emulator(tmp_path, {"MCLE_SPARK_IMAGE": "spark-exit-1"}):
        emr = client(engine.url, "emr")
        upload(engine.url, "code", main="print(1)")
        with pytest.raises(ClientError) as e:
            flow(emr, BootstrapActions=[{"Name": "b", "ScriptBootstrapAction": {"Path": "s3://c/b"}}])
        assert code(e) == "ValidationException"
        with pytest.raises(ClientError):
            flow(emr, Configurations=[{"Classification": "hive-site", "Properties": {}}])

        cid = flow(emr)
        jar = {"Name": "jar", "ActionOnFailure": "CONTINUE", "HadoopJarStep": {"Jar": "s3://code/a.jar"}}
        ids = emr.add_job_flow_steps(JobFlowId=cid, Steps=[
            jar, submit("--packages", "a:b:1", "s3://code/main.py"), submit("s3://code/none.py"),
            submit("s3://code/main.py", action="TERMINATE_CLUSTER"), submit("s3://code/main.py")])["StepIds"]
        steps = [finished_step(emr, cid, i) for i in ids]
        messages = [s["Status"].get("FailureDetails", {}).get("Message", "") for s in steps]
        assert [s["Status"]["State"] for s in steps] == ["FAILED"] * 4 + ["CANCELLED"], steps
        assert "command-runner.jar" in messages[0] and "--packages" in messages[1]
        assert "cannot read s3://code/none.py" in messages[2] and "code 1" in messages[3]
        status = cluster(emr, cid)["Status"]
        assert status["State"] == "TERMINATED_WITH_ERRORS"
        assert status["StateChangeReason"]["Code"] == "STEP_FAILURE"


@linux
def test_cancel_and_terminate_running_steps(tmp_path):
    for engine in emulator(tmp_path, {"MCLE_SPARK_IMAGE": "spark"}):
        emr = client(engine.url, "emr")
        upload(engine.url, "code", main="print(1)")
        cid = flow(emr, Steps=[submit("s3://code/main.py", name="one"), submit("s3://code/main.py", name="two")])

        def states():
            return [s["Status"]["State"] for s in emr.list_steps(ClusterId=cid)["Steps"]][::-1]

        def runs():
            return len(engine.commands("run "))

        until(lambda: runs() == 1, "the first step's container")
        assert states() == ["RUNNING", "PENDING"]
        assert cluster(emr, cid)["Status"]["State"] == "RUNNING"
        first = emr.list_steps(ClusterId=cid, StepStates=["RUNNING"])["Steps"][0]["Id"]
        emr.cancel_steps(ClusterId=cid, StepIds=[first])
        until(lambda: runs() == 2, "the second step's container")
        assert states() == ["CANCELLED", "RUNNING"]
        emr.terminate_job_flows(JobFlowIds=[cid])
        assert states() == ["CANCELLED", "INTERRUPTED"]
        until(lambda: len([c for ids in engine.removed() for c in ids]) >= 2, "the containers to go")
