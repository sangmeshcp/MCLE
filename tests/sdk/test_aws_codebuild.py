# verifies(L2): aws/codebuild: CreateProject, UpdateProject, DeleteProject, BatchGetProjects, ListProjects
# verifies(L2): aws/codebuild: ImportSourceCredentials, ListSourceCredentials, DeleteSourceCredentials
# verifies(L2): aws/codebuild: ListBuilds, ListBuildsForProject, BatchGetBuilds, BatchDeleteBuilds
# verifies(L1): aws/codebuild: StartBuild, StartBuildBatch
import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

ROLE = "arn:aws:iam::000000000000:role/build"


def client(sandbox):
    url, sb = sandbox
    return boto3.client("codebuild", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x",
                        config=Config(retries={"max_attempts": 1}))


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def project(name, **over):
    return dict({"name": name, "serviceRole": ROLE,
                 "source": {"type": "NO_SOURCE", "buildspec": "version: 0.2"},
                 "artifacts": {"type": "NO_ARTIFACTS"},
                 "environment": {"type": "LINUX_CONTAINER", "image": "img",
                                 "computeType": "BUILD_GENERAL1_SMALL"}}, **over)


def test_projects(sandbox):
    cb = client(sandbox)
    made = cb.create_project(**project("one", tags=[{"key": "a", "value": "1"}]))["project"]
    assert made["arn"] == "arn:aws:codebuild:us-east-1:000000000000:project/one"
    assert made["timeoutInMinutes"] == 60 and made["environment"]["environmentVariables"] == []
    cb.create_project(**project("two"))
    assert code(cb.create_project, **project("one")) == "ResourceAlreadyExistsException"
    assert code(cb.create_project, **project("bad", source={"type": "S3"})) == "InvalidInputException"
    assert code(cb.create_project, **project("bad", badgeEnabled=True)) == "InvalidInputException"
    assert code(cb.update_project, name="one", serviceRole="not-a-role") == "InvalidInputException"
    assert cb.update_project(name="one", description="d")["project"]["description"] == "d"
    assert cb.list_projects(sortOrder="DESCENDING")["projects"] == ["two", "one"]
    got = cb.batch_get_projects(names=["one", made["arn"], "nope"])
    assert len(got["projects"]) == 2 and got["projectsNotFound"] == ["nope"]

    assert cb.list_builds()["ids"] == [] and cb.list_builds_for_project(projectName="one")["ids"] == []
    assert cb.batch_get_builds(ids=["one:x"])["buildsNotFound"] == ["one:x"]
    assert cb.batch_delete_builds(ids=["one:x"])["buildsNotDeleted"][0]["id"] == "one:x"
    for call in (cb.start_build, cb.start_build_batch):
        with pytest.raises(ClientError) as e:
            call(projectName="one")
        assert "does not run builds" in e.value.response["Error"]["Message"]
    assert code(cb.start_build, projectName="nope") == "ResourceNotFoundException"
    cb.delete_project(name="one")
    cb.delete_project(name="two")
    assert cb.list_projects()["projects"] == []


def test_source_credentials(sandbox):
    cb = client(sandbox)
    args = {"token": "t", "serverType": "GITHUB", "authType": "PERSONAL_ACCESS_TOKEN"}
    arn = cb.import_source_credentials(**args)["arn"]
    assert code(cb.import_source_credentials, shouldOverwrite=False, **args) == "ResourceAlreadyExistsException"
    assert cb.list_source_credentials()["sourceCredentialsInfos"][0]["arn"] == arn
    cb.delete_source_credentials(arn=arn)
    assert code(cb.delete_source_credentials, arn=arn) == "ResourceNotFoundException"
