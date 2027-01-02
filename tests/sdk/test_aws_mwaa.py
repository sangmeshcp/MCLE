# verifies(L2): aws/mwaa: CreateEnvironment, GetEnvironment, ListEnvironments, UpdateEnvironment, DeleteEnvironment
# verifies(L2): aws/mwaa: InvokeRestApi, TagResource, UntagResource, ListTagsForResource
# verifies(L1): aws/mwaa: CreateCliToken, CreateWebLoginToken
"""MWAA: records, and environments over the stand-in container CLI. No real Airflow image runs."""
import pytest
import boto3
from botocore.config import Config
from botocore.exceptions import ClientError

from compute_fake import emulator, linux, until
from test_aws_iam_resources import client


def airflow(url):
    return boto3.client("mwaa", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id="test", aws_secret_access_key="test",
                        config=Config(inject_host_prefix=False, retries={"max_attempts": 1}))

NETWORK = {"SubnetIds": ["subnet-1", "subnet-2"], "SecurityGroupIds": ["sg-1"]}


def code(error):
    return error.value.response["Error"]["Code"]


def create(m, name, **extra):
    extra.setdefault("NetworkConfiguration", NETWORK)
    return m.create_environment(
        Name=name, ExecutionRoleArn="arn:aws:iam::000000000000:role/airflow",
        SourceBucketArn="arn:aws:s3:::mwaa-dags", DagS3Path="dags", **extra)


def bucket(url):
    s3 = client(url, "s3")
    if not any(b["Name"] == "mwaa-dags" for b in s3.list_buckets()["Buckets"]):
        s3.create_bucket(Bucket="mwaa-dags")
    s3.put_object(Bucket="mwaa-dags", Key="dags/a.py", Body=b"print(1)")
    s3.put_object(Bucket="mwaa-dags", Key="dags/sub/b.py", Body=b"print(2)")
    return s3


def environment(m, name="e"):
    return m.get_environment(Name=name)["Environment"]


def test_records(mcle):
    bucket(mcle)
    m = airflow(mcle)
    arn = create(m, "e", Tags={"a": "1"}, LoggingConfiguration={
        "TaskLogs": {"Enabled": True, "LogLevel": "INFO"}})["Arn"]
    found = environment(m)
    assert (found["Status"], found["EnvironmentClass"]) == ("AVAILABLE", "mw1.small")
    assert "airflow-e-Task" in found["LoggingConfiguration"]["TaskLogs"]["CloudWatchLogGroupArn"]
    with pytest.raises(ClientError) as e:
        create(m, "e")
    assert code(e) == "ValidationException"
    with pytest.raises(ClientError) as e:
        create(m, "f", EnvironmentClass="mw9.huge")
    assert code(e) == "ValidationException"
    m.update_environment(Name="e", MaxWorkers=5)
    assert environment(m)["MaxWorkers"] == 5
    assert environment(m)["LastUpdate"]["Status"] == "SUCCESS"
    m.tag_resource(ResourceArn=arn, Tags={"b": "2"})
    m.untag_resource(ResourceArn=arn, tagKeys=["a"])
    assert m.list_tags_for_resource(ResourceArn=arn)["Tags"] == {"b": "2"}
    assert m.list_environments()["Environments"] == ["e"]
    for call in (m.create_web_login_token, m.create_cli_token):
        with pytest.raises(ClientError) as e:
            call(Name="e")
        assert code(e) == "ValidationException"
    m.delete_environment(Name="e")
    with pytest.raises(ClientError) as e:
        environment(m)
    assert code(e) == "ResourceNotFoundException"


@linux
def test_running(tmp_path):
    for engine in emulator(tmp_path, {"MCLE_AIRFLOW_IMAGE": "airflow-serve"}):
        bucket(engine.url)
        m = airflow(engine.url)
        with pytest.raises(ClientError) as e:
            create(m, "e", RequirementsS3Path="requirements.txt")
        assert code(e) == "ValidationException"
        create(m, "e", AirflowConfigurationOptions={"core.dag_concurrency": "3"},
               LoggingConfiguration={"SchedulerLogs": {"Enabled": True, "LogLevel": "INFO"}})
        found = until(lambda: (e := environment(m))["Status"] == "AVAILABLE" and e, "the environment")
        assert found["WebserverUrl"].startswith("127.0.0.1:")
        run = engine.commands("run ")[0]
        assert "airflow-serve standalone" in run and "/opt/airflow/dags" in run
        assert "AWS_SECRET_ACCESS_KEY=" not in run
        answer = m.invoke_rest_api(Name="e", Path="/dags", Method="GET",
                                   QueryParameters={"limit": 2})
        seen = answer["RestApiResponse"]
        assert seen["path"] == "/api/v2/dags?limit=2", seen
        assert seen["env"]["AIRFLOW__CORE__DAG_CONCURRENCY"] == "3"
        assert m.create_web_login_token(Name="e")["WebServerHostname"] == found["WebserverUrl"]
        assert m.create_cli_token(Name="e")["CliToken"]
        logs = client(engine.url, "logs")
        until(lambda: any(g["logGroupName"] == "airflow-e-Scheduler"
                          for g in logs.describe_log_groups()["logGroups"]), "the logs")
        m.update_environment(Name="e", MaxWorkers=4)
        until(lambda: len(engine.commands("run ")) == 2, "a new container")
        until(lambda: environment(m)["Status"] == "AVAILABLE", "the environment")
        m.delete_environment(Name="e")
        until(lambda: sum(len(r) for r in engine.removed()) >= 2, "the containers to go")
