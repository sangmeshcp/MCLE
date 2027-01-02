"""EMR, Glue, Managed Service for Apache Flink and MWAA on the real Spark, Flink and Airflow
images (the `sidecars` CI job sets MCLE_TEST_SIDECARS)."""
import os
import subprocess

import boto3
import pytest
from botocore.config import Config

from conftest import start
from test_aws_iam_resources import client
from test_compute_real import LABELLED, REAL, cli, diagnose, wait

pytestmark = pytest.mark.skipif(not REAL, reason="set MCLE_TEST_SIDECARS=docker or podman")

SPARK = "spark:3.5.10-python3"
FLINK = "flink:1.20-java17"
AIRFLOW = "apache/airflow:3.3.2"
TRINO = "trinodb/trino:484"
# Over 1 GB, so only when asked for: MCLE_TEST_TRINO=1, or the `trino` input of the ci workflow.
WITH_TRINO = os.environ.get("MCLE_TEST_TRINO") == "1"
ROLE = "arn:aws:iam::000000000000:role/analytics"
SCRIPT = """from pyspark.sql import SparkSession
spark = SparkSession.builder.getOrCreate()
print("rows", spark.range(100).count(), flush=True)
spark.stop()
"""
DAG = """from airflow.sdk import DAG
with DAG("mcle_real", schedule=None):
    pass
"""


def pull(image):
    subprocess.run([REAL, "pull", "-q", image], check=True, capture_output=True, timeout=600)


@pytest.fixture(scope="module")
def mcle():
    queries = {"MCLE_ATHENA_QUERIES": "trino"} if WITH_TRINO else {}
    server = start({"MCLE_SIDECARS": REAL, "MCLE_SIDECAR_TIMEOUT": "300", **queries})
    url = next(server)
    yield url
    next(server, None)
    assert cli(*LABELLED).strip() == "", f"containers were left behind\n{diagnose()}"


def bucket(mcle, name, key, body):
    s3 = client(mcle, "s3")
    s3.create_bucket(Bucket=name)
    s3.put_object(Bucket=name, Key=key, Body=body)
    return s3


def logged(mcle, group):
    logs = client(mcle, "logs")
    streams = logs.describe_log_streams(logGroupName=group)["logStreams"]
    return [e["message"] for s in streams for e in logs.get_log_events(
        logGroupName=group, logStreamName=s["logStreamName"], startFromHead=True)["events"]]


def test_emr_step(mcle):
    pull(SPARK)
    # The script is read from MCLE's S3 and the step's log written back to it. The plain image has
    # no S3 connector, so the script itself reads and writes no s3:// path.
    s3 = bucket(mcle, "real-emr", "step.py", SCRIPT)
    emr = client(mcle, "emr")
    cluster = emr.run_job_flow(
        Name="real", ReleaseLabel="emr-7.5.0", LogUri="s3://real-emr/logs/",
        Instances={"KeepJobFlowAliveWhenNoSteps": True, "InstanceGroups": [
            {"InstanceRole": "MASTER", "InstanceType": "m5.xlarge", "InstanceCount": 1}]},
        JobFlowRole="EMR_EC2_DefaultRole", ServiceRole="EMR_DefaultRole")["JobFlowId"]
    step = emr.add_job_flow_steps(JobFlowId=cluster, Steps=[{
        "Name": "s", "ActionOnFailure": "CONTINUE", "HadoopJarStep": {
            "Jar": "command-runner.jar", "Args": ["spark-submit", "s3://real-emr/step.py"]}}])["StepIds"][0]
    state = lambda: emr.describe_step(ClusterId=cluster, StepId=step)["Step"]["Status"]
    done = wait(lambda: (s := state())["State"] not in ("PENDING", "RUNNING") and s, "the step", 300)
    key = f"logs/{cluster}/steps/{step}/stderr"
    log = wait(lambda: s3.get_object(Bucket="real-emr", Key=key)["Body"].read().decode(), "the log", 30)
    assert done["State"] == "COMPLETED" and "rows 100" in log, f"{done}\n{log[-3000:]}"
    emr.terminate_job_flows(JobFlowIds=[cluster])


def test_glue_job(mcle):
    pull(SPARK)
    bucket(mcle, "real-glue", "job.py", SCRIPT)
    glue = client(mcle, "glue")
    glue.create_job(Name="real", Role=ROLE, Command={
        "Name": "glueetl", "ScriptLocation": "s3://real-glue/job.py"})
    run = glue.start_job_run(JobName="real")["JobRunId"]
    state = lambda: glue.get_job_run(JobName="real", RunId=run)["JobRun"]
    done = wait(lambda: (r := state())["JobRunState"] not in ("STARTING", "RUNNING") and r, "the run", 300)
    lines = wait(lambda: logged(mcle, "/aws-glue/jobs/output"), "the log", 30)
    assert done["JobRunState"] == "SUCCEEDED" and any("rows 100" in l for l in lines), (done, lines[-40:])


def test_flink_application_runs(mcle):
    pull(FLINK)
    # An example job of the image, which runs until it is stopped on events it makes itself.
    jar = subprocess.run(
        [REAL, "run", "--rm", "--entrypoint", "cat", FLINK,
         "/opt/flink/examples/streaming/StateMachineExample.jar"],
        check=True, capture_output=True, timeout=120).stdout
    bucket(mcle, "real-flink", "app.jar", jar)
    kda = client(mcle, "kinesisanalyticsv2")
    made = kda.create_application(
        ApplicationName="real", RuntimeEnvironment="FLINK-1_20", ServiceExecutionRole=ROLE,
        CloudWatchLoggingOptions=[{
            "LogStreamARN": "arn:aws:logs:us-east-1:000000000000:log-group:real-flink:log-stream:s"}],
        ApplicationConfiguration={"ApplicationCodeConfiguration": {
            "CodeContentType": "ZIPFILE", "CodeContent": {"S3ContentLocation": {
                "BucketARN": "arn:aws:s3:::real-flink", "FileKey": "app.jar"}}}})
    kda.start_application(ApplicationName="real")

    def running():
        status = kda.describe_application(ApplicationName="real")["ApplicationDetail"]["ApplicationStatus"]
        # MCLE's status follows the containers; Flink's own log says the job runs.
        lines = logged(mcle, "real-flink")
        return status == "RUNNING" and any("from state CREATED to RUNNING" in l for l in lines)

    wait(running, "the job to run", 240)
    kda.stop_application(ApplicationName="real")
    kda.delete_application(ApplicationName="real",
                           CreateTimestamp=made["ApplicationDetail"]["CreateTimestamp"])


def test_mwaa_environment_answers(mcle):
    pull(AIRFLOW)
    bucket(mcle, "real-mwaa", "dags/real.py", DAG)
    mwaa = boto3.client("mwaa", endpoint_url=mcle, region_name="us-east-1",
                        aws_access_key_id="test", aws_secret_access_key="test",
                        config=Config(inject_host_prefix=False, read_timeout=120))
    mwaa.create_environment(
        Name="real", ExecutionRoleArn=ROLE, SourceBucketArn="arn:aws:s3:::real-mwaa",
        DagS3Path="dags", NetworkConfiguration={
            "SubnetIds": ["subnet-1", "subnet-2"], "SecurityGroupIds": ["sg-1"]})

    def call(path):
        return mwaa.invoke_rest_api(Name="real", Path=path, Method="GET")["RestApiResponse"]

    try:
        wait(lambda: call("/monitor/health")["scheduler"]["status"] == "healthy", "Airflow", 360)
        wait(lambda: "mcle_real" in [d["dag_id"] for d in call("/dags")["dags"]], "the DAG", 240)
    finally:
        mwaa.delete_environment(Name="real")


@pytest.mark.skipif(not WITH_TRINO, reason="set MCLE_TEST_TRINO=1 to run Trino")
def test_athena_query_on_trino(mcle):
    pull(TRINO)
    s3 = bucket(mcle, "real-athena", "t/rows.csv", "1\n2\n3\n")
    glue, athena = client(mcle, "glue"), client(mcle, "athena")
    glue.create_database(DatabaseInput={"Name": "real"})
    glue.create_table(DatabaseName="real", TableInput={
        "Name": "t", "TableType": "EXTERNAL_TABLE",
        "StorageDescriptor": {
            "Columns": [{"Name": "n", "Type": "string"}], "Location": "s3://real-athena/t/",
            "InputFormat": "org.apache.hadoop.mapred.TextInputFormat",
            "OutputFormat": "org.apache.hadoop.hive.ql.io.HiveIgnoreKeyTextOutputFormat",
            "SerdeInfo": {"SerializationLibrary": "org.apache.hadoop.hive.serde2.lazy.LazySimpleSerDe",
                          "Parameters": {"field.delim": ","}}}})
    query = athena.start_query_execution(
        QueryString="SELECT sum(CAST(n AS bigint)) AS total FROM t",
        QueryExecutionContext={"Database": "real"},
        ResultConfiguration={"OutputLocation": "s3://real-athena/out/"})["QueryExecutionId"]
    state = lambda: athena.get_query_execution(QueryExecutionId=query)["QueryExecution"]["Status"]
    done = wait(lambda: (s := state())["State"] not in ("QUEUED", "RUNNING") and s, "the query", 420)
    assert done["State"] == "SUCCEEDED", f"{done}\n{diagnose()}"
    rows = athena.get_query_results(QueryExecutionId=query)["ResultSet"]["Rows"]
    assert rows[1]["Data"][0]["VarCharValue"] == "6", rows
    assert s3.get_object(Bucket="real-athena", Key=f"out/{query}.csv")["Body"].read() == b'"total"\n"6"\n'
