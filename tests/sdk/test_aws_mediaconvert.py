# verifies(L2): aws/mediaconvert: CreateQueue, GetQueue, ListQueues, UpdateQueue, DeleteQueue
# verifies(L2): aws/mediaconvert: CreatePreset, GetPreset, ListPresets, UpdatePreset, DeletePreset
# verifies(L2): aws/mediaconvert: CreateJobTemplate, GetJobTemplate, ListJobTemplates, UpdateJobTemplate
# verifies(L2): aws/mediaconvert: DeleteJobTemplate, TagResource, UntagResource, ListTagsForResource
# verifies(L2): aws/mediaconvert: PutPolicy, GetPolicy, DeletePolicy, DescribeEndpoints
"""MediaConvert records over boto3."""
import pytest
from botocore.exceptions import ClientError

from test_aws_iam_resources import client


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_queues_presets_and_templates(mcle):
    mc = client(mcle, "mediaconvert")
    assert mc.describe_endpoints()["Endpoints"][0]["Url"].startswith("http")
    queue = mc.create_queue(Name="batch", Description="d", Tags={"a": "1"})["Queue"]
    assert queue["Status"] == "ACTIVE"
    assert code(mc.create_queue, Name="batch") == "ConflictException"
    mc.update_queue(Name="batch", Status="PAUSED")
    assert mc.get_queue(Name="batch")["Queue"]["Status"] == "PAUSED"
    assert [q["Name"] for q in mc.list_queues()["Queues"]] == ["Default", "batch"]
    assert code(mc.delete_queue, Name="Default") == "BadRequestException"

    mc.create_preset(Name="p", Category="web", Settings={})
    mc.update_preset(Name="p", Description="new")
    assert mc.get_preset(Name="p")["Preset"]["Description"] == "new"
    assert [p["Name"] for p in mc.list_presets(Category="web")["Presets"]] == ["p"]

    assert code(mc.create_job_template, Name="t", Queue="nowhere", Settings={}) == "NotFoundException"
    mc.create_job_template(Name="t", Queue=queue["Arn"], Settings={})
    mc.update_job_template(Name="t", Priority=3)
    assert mc.get_job_template(Name="t")["JobTemplate"]["Priority"] == 3
    assert len(mc.list_job_templates()["JobTemplates"]) == 1

    mc.tag_resource(Arn=queue["Arn"], Tags={"b": "2"})
    mc.untag_resource(Arn=queue["Arn"], TagKeys=["a"])
    assert mc.list_tags_for_resource(Arn=queue["Arn"])["ResourceTags"]["Tags"] == {"b": "2"}

    mc.put_policy(Policy={"HttpInputs": "DISALLOWED"})
    assert mc.get_policy()["Policy"]["HttpInputs"] == "DISALLOWED"
    mc.delete_policy()
    assert mc.get_policy()["Policy"]["HttpInputs"] == "ALLOWED"

    mc.delete_job_template(Name="t")
    mc.delete_preset(Name="p")
    mc.delete_queue(Name="batch")
    assert code(mc.get_queue, Name="batch") == "NotFoundException"
