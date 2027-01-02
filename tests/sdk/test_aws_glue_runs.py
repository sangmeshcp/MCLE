# verifies(L2): aws/glue: StartJobRun, GetJobRun, GetJobRuns, BatchStopJobRun
"""Glue job runs over the stand-in container CLI: what is checked is what MCLE asks of it and
what the API reports. No real Spark image runs."""
import pytest
from botocore.exceptions import ClientError

from compute_fake import emulator, linux, until
from test_aws_iam_resources import client

ROLE = "arn:aws:iam::000000000000:role/glue"


def setup(url, command="glueetl", script="print(1)", **job):
    s3 = client(url, "s3")
    s3.create_bucket(Bucket="glue-code")
    s3.put_object(Bucket="glue-code", Key="main.py", Body=script)
    s3.put_object(Bucket="glue-code", Key="lib.zip", Body=b"PK")
    g = client(url, "glue")
    g.create_job(Name="j", Role=ROLE,
                 Command={"Name": command, "ScriptLocation": "s3://glue-code/main.py"}, **job)
    return g


def finished(g, run):
    def done():
        found = g.get_job_run(JobName="j", RunId=run)["JobRun"]
        return found if found["JobRunState"] not in ("STARTING", "RUNNING") else None
    return until(done, f"run {run} to finish")


def code(error):
    return error.value.response["Error"]["Code"]


@linux
def test_spark_run(tmp_path):
    for engine in emulator(tmp_path, {"MCLE_SPARK_IMAGE": "spark-exit-0"}):
        g = setup(engine.url, DefaultArguments={"--extra-py-files": "s3://glue-code/lib.zip",
                                                "--conf": "spark.a=1 --conf spark.b=2", "--x": "1"},
                  NonOverridableArguments={"--fixed": "f"})
        run = g.start_job_run(JobName="j", Arguments={"--x": "2", "--fixed": "no"})["JobRunId"]
        found = finished(g, run)
        assert found["JobRunState"] == "SUCCEEDED", found
        assert found["Arguments"] == {"--x": "2", "--fixed": "no"}
        command = engine.commands("run ")[0]
        for part in ("--conf spark.a=1 --conf spark.b=2", "--py-files /opt/mcle/files/",
                     "--x 2", "--fixed f", "--JOB_NAME j", f"--JOB_RUN_ID {run}"):
            assert part in command, (part, command)
        logs = client(engine.url, "logs")
        events = logs.get_log_events(logGroupName="/aws-glue/jobs/output", logStreamName=run)["events"]
        assert any("started spark-exit-0" in e["message"] for e in events)
        assert [r["Id"] for r in g.get_job_runs(JobName="j")["JobRuns"]] == [run]
        stopped = g.batch_stop_job_run(JobName="j", JobRunIds=[run, "jr_none"])
        assert [e["ErrorDetail"]["ErrorCode"] for e in stopped["Errors"]] == [
            "InvalidInputException", "EntityNotFoundException"]


@linux
def test_failures_retries_and_awsglue(tmp_path):
    for engine in emulator(tmp_path, {"MCLE_SPARK_IMAGE": "spark-exit-2"}):
        g = setup(engine.url, command="pythonshell", MaxRetries=1)
        run = g.start_job_run(JobName="j")["JobRunId"]
        until(lambda: len(g.get_job_runs(JobName="j")["JobRuns"]) == 2, "the retry")
        retry = finished(g, f"{run}_attempt_1")
        assert (retry["Attempt"], retry["PreviousRunId"]) == (1, run)
        assert retry["JobRunState"] == "FAILED" and "code 2" in retry["ErrorMessage"]
        assert "--entrypoint=python3" in engine.commands("run ")[0]

        client(engine.url, "s3").put_object(Bucket="glue-code", Key="main.py",
                                            Body="import sys\nfrom awsglue.context import GlueContext\n")
        before = len(engine.commands("run "))
        g.update_job(JobName="j", JobUpdate={"Role": ROLE, "Command": {
            "Name": "glueetl", "ScriptLocation": "s3://glue-code/main.py"}})
        found = finished(g, g.start_job_run(JobName="j")["JobRunId"])
        assert found["JobRunState"] == "FAILED" and "awsglue" in found["ErrorMessage"]
        assert len(engine.commands("run ")) == before
        with pytest.raises(ClientError) as e:
            g.start_job_run(JobName="j", Arguments={"--additional-python-modules": "x"})
        assert code(e) == "InvalidInputException"


@linux
def test_concurrency_and_stop(tmp_path):
    for engine in emulator(tmp_path, {"MCLE_SPARK_IMAGE": "spark"}):
        g = setup(engine.url)
        run = g.start_job_run(JobName="j")["JobRunId"]
        with pytest.raises(ClientError) as e:
            g.start_job_run(JobName="j")
        assert code(e) == "ConcurrentRunsExceededException"
        until(lambda: engine.commands("run "), "the container")
        done = g.batch_stop_job_run(JobName="j", JobRunIds=[run])["SuccessfulSubmissions"]
        assert done == [{"JobName": "j", "JobRunId": run}]
        assert g.get_job_run(JobName="j", RunId=run)["JobRun"]["JobRunState"] == "STOPPED"
        until(lambda: engine.removed(), "the container to go")
