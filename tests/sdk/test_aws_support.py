# verifies(L2): aws/support: CreateCase, DescribeCases, AddCommunicationToCase, DescribeCommunications, ResolveCase
# verifies(L2): aws/support: AddAttachmentsToSet, DescribeAttachment, DescribeSeverityLevels
import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError


def client(sandbox):
    url, sb = sandbox
    return boto3.client("support", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x",
                        config=Config(retries={"max_attempts": 1}))


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_cases_and_attachments(sandbox):
    s = client(sandbox)
    assert [v["code"] for v in s.describe_severity_levels()["severityLevels"]][0] == "low"
    made = s.add_attachments_to_set(attachments=[{"fileName": "log.txt", "data": b"hello"}])
    case = s.create_case(subject="s", communicationBody="first",
                         attachmentSetId=made["attachmentSetId"])["caseId"]
    s.add_communication_to_case(caseId=case, communicationBody="second")
    said = s.describe_communications(caseId=case)["communications"]
    assert [c["body"] for c in said] == ["second", "first"]
    attachment = said[1]["attachmentSet"][0]["attachmentId"]
    assert s.describe_attachment(attachmentId=attachment)["attachment"]["data"] == b"hello"
    assert s.resolve_case(caseId=case)["initialCaseStatus"] == "unassigned"
    assert s.describe_cases()["cases"] == []
    got = s.describe_cases(includeResolvedCases=True)["cases"][0]
    assert got["status"] == "resolved" and len(got["recentCommunications"]["communications"]) == 2
    assert code(s.describe_communications, caseId="case-none") == "CaseIdNotFound"
    if "dryRun" in s.meta.service_model.operation_model("CreateCase").input_shape.members:
        assert code(s.create_case, subject="s", communicationBody="b", dryRun=True) == "DryRunOperationException"
