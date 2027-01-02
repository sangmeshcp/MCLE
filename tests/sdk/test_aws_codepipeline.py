# verifies(L2): aws/codepipeline: CreatePipeline, GetPipeline, UpdatePipeline, DeletePipeline, ListPipelines, GetPipelineState
# verifies(L2): aws/codepipeline: DisableStageTransition, EnableStageTransition, ListPipelineExecutions, ListActionExecutions, GetPipelineExecution
# verifies(L2): aws/codepipeline: TagResource, UntagResource, ListTagsForResource
# verifies(L1): aws/codepipeline: StartPipelineExecution
import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError


def client(sandbox):
    url, sb = sandbox
    return boto3.client("codepipeline", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x",
                        config=Config(retries={"max_attempts": 1}))


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def action(name, category, provider, **over):
    return dict({"name": name, "actionTypeId": {"category": category, "owner": "AWS",
                                                "provider": provider, "version": "1"}}, **over)


def declaration(name="p"):
    return {"name": name, "roleArn": "arn:aws:iam::000000000000:role/pipe",
            "artifactStore": {"type": "S3", "location": "artifacts"},
            "stages": [
                {"name": "Source", "actions": [action("src", "Source", "S3",
                                                      outputArtifacts=[{"name": "out"}])]},
                {"name": "Deploy", "actions": [action("put", "Deploy", "S3",
                                                      inputArtifacts=[{"name": "out"}])]}]}


def test_pipelines(sandbox):
    cp = client(sandbox)
    made = cp.create_pipeline(pipeline=declaration(), tags=[{"key": "a", "value": "1"}])["pipeline"]
    assert made["version"] == 1 and made["stages"][0]["actions"][0]["runOrder"] == 1
    assert code(cp.create_pipeline, pipeline=declaration()) == "PipelineNameInUseException"
    broken = declaration("q")
    broken["stages"][1]["actions"][0]["inputArtifacts"] = [{"name": "nothing"}]
    assert code(cp.create_pipeline, pipeline=broken) == "InvalidStructureException"
    changed = declaration()
    changed["stages"][1]["name"] = "Release"
    assert cp.update_pipeline(pipeline=changed)["pipeline"]["version"] == 2
    assert cp.get_pipeline(name="p", version=1)["pipeline"]["stages"][1]["name"] == "Deploy"
    got = cp.get_pipeline(name="p")
    arn = got["metadata"]["pipelineArn"]
    assert arn == "arn:aws:codepipeline:us-east-1:000000000000:p"
    assert [p["name"] for p in cp.list_pipelines()["pipelines"]] == ["p"]
    cp.disable_stage_transition(pipelineName="p", stageName="Release", transitionType="Inbound", reason="hold")
    state = cp.get_pipeline_state(name="p")["stageStates"][1]["inboundTransitionState"]
    assert state["enabled"] is False and state["disabledReason"] == "hold"
    cp.enable_stage_transition(pipelineName="p", stageName="Release", transitionType="Inbound")
    assert cp.get_pipeline_state(name="p")["stageStates"][1]["inboundTransitionState"]["enabled"] is True
    assert cp.list_pipeline_executions(pipelineName="p")["pipelineExecutionSummaries"] == []
    assert cp.list_action_executions(pipelineName="p")["actionExecutionDetails"] == []
    assert code(cp.get_pipeline_execution, pipelineName="p", pipelineExecutionId="x") \
        == "PipelineExecutionNotFoundException"
    with pytest.raises(ClientError) as e:
        cp.start_pipeline_execution(name="p")
    assert "does not run pipelines" in e.value.response["Error"]["Message"]
    cp.tag_resource(resourceArn=arn, tags=[{"key": "b", "value": "2"}])
    cp.untag_resource(resourceArn=arn, tagKeys=["a"])
    assert cp.list_tags_for_resource(resourceArn=arn)["tags"] == [{"key": "b", "value": "2"}]
    cp.delete_pipeline(name="p")
    assert code(cp.get_pipeline, name="p") == "PipelineNotFoundException"
