"""SES v1 and v2 on the mail engine (RFC 0011): nothing is delivered, everything is captured."""

import json
import urllib.request
from email.message import EmailMessage

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

from conftest import start

ACCOUNT = "000000000000"


def client(sandbox, service):
    url, sb = sandbox
    return boto3.client(service, endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["env"]["AWS_ACCESS_KEY_ID"], aws_secret_access_key="topsecretvalue",
                        config=Config(retries={"max_attempts": 1}))


def mailbox(sandbox, query="", method="GET"):
    url, sb = sandbox
    req = urllib.request.Request(f"{url}/_mcle/mailbox{query}", headers={"x-mcle-sandbox": sb["id"]},
                                 method=method)
    return json.load(urllib.request.urlopen(req))


def code(excinfo):
    return excinfo.value.response["Error"]["Code"]


def message(subject="Hello", text="hi there"):
    return {"Subject": {"Data": subject}, "Body": {"Text": {"Data": text}}}


# verifies(L2): aws/ses:VerifyEmailIdentity,VerifyDomainIdentity,VerifyEmailAddress,DeleteIdentity
# verifies(L2): aws/ses:DeleteVerifiedEmailAddress,ListIdentities,ListVerifiedEmailAddresses
# verifies(L2): aws/ses:GetIdentityVerificationAttributes,GetSendQuota,SendEmail
def test_v1_identities_and_send(sandbox):
    ses = client(sandbox, "ses")
    with pytest.raises(ClientError) as e:
        ses.send_email(Source="app@example.com", Destination={"ToAddresses": ["a@x.io"]}, Message=message())
    assert code(e) == "MessageRejected"
    assert "app@example.com" in e.value.response["Error"]["Message"]
    assert mailbox(sandbox) == []

    ses.verify_email_identity(EmailAddress="app@example.com")
    ses.verify_email_address(EmailAddress="old@example.org")
    token = ses.verify_domain_identity(Domain="corp.test")["VerificationToken"]
    assert set(ses.list_identities()["Identities"]) == {"app@example.com", "old@example.org", "corp.test"}
    assert ses.list_identities(IdentityType="Domain")["Identities"] == ["corp.test"]
    assert "app@example.com" in ses.list_verified_email_addresses()["VerifiedEmailAddresses"]
    attrs = ses.get_identity_verification_attributes(Identities=["app@example.com", "corp.test", "no@x.io"])
    attrs = attrs["VerificationAttributes"]
    assert attrs["app@example.com"] == {"VerificationStatus": "Success"}
    assert attrs["corp.test"]["VerificationToken"] == token
    assert "no@x.io" not in attrs
    assert ses.get_send_quota()["MaxSendRate"] == 100.0

    sent = ses.send_email(
        Source="App <app@example.com>",
        Destination={"ToAddresses": ["a@x.io"], "CcAddresses": ["c@x.io"], "BccAddresses": ["b@x.io"]},
        Message={"Subject": {"Data": "Reset"}, "Body": {"Text": {"Data": "link"}, "Html": {"Data": "<a>link</a>"}}},
        ReplyToAddresses=["help@example.com"], Tags=[{"Name": "kind", "Value": "reset"}])
    ses.send_email(Source="anyone@mail.corp.test", Destination={"ToAddresses": ["d@x.io"]}, Message=message())
    rows = mailbox(sandbox)
    assert [r["from"] for r in rows] == ["App <app@example.com>", "anyone@mail.corp.test"]
    first = rows[0]
    assert first["id"] == sent["MessageId"]
    assert (first["channel"], first["cloud"], first["service"]) == ("email", "aws", "ses")
    assert (first["to"], first["cc"], first["bcc"]) == (["a@x.io"], ["c@x.io"], ["b@x.io"])
    assert (first["subject"], first["text"], first["html"]) == ("Reset", "link", "<a>link</a>")
    assert first["reply_to"] == ["help@example.com"] and first["tags"] == {"kind": "reset"}
    assert {r["outcome"] for r in first["recipients"]} == {"delivered"}
    assert "topsecretvalue" not in json.dumps(rows)
    assert sandbox[1]["env"]["AWS_ACCESS_KEY_ID"] not in json.dumps(rows)
    assert len(mailbox(sandbox, "?to=b@x.io")) == 1
    assert len(mailbox(sandbox, "?from=corp.test&channel=email&since=2000-01-01T00:00:00Z")) == 1
    assert mailbox(sandbox, "?channel=sms") == []

    ses.delete_identity(Identity="app@example.com")
    ses.delete_verified_email_address(EmailAddress="old@example.org")
    assert ses.list_identities()["Identities"] == ["corp.test"]
    assert mailbox(sandbox, method="DELETE") == {"cleared": 2}
    assert mailbox(sandbox) == []


def test_v1_limits_and_injection(sandbox):
    ses = client(sandbox, "ses")
    ses.verify_email_identity(EmailAddress="app@example.com")

    def send(**over):
        args = dict(Source="app@example.com", Destination={"ToAddresses": ["a@x.io"]}, Message=message())
        args.update(over)
        with pytest.raises(ClientError) as e:
            ses.send_email(**args)
        return code(e)

    assert send(Destination={"ToAddresses": ["a@x.io"] * 51}) == "InvalidParameterValue"
    assert send(Destination={"ToAddresses": ["a@x.io\r\nBcc: e@x.io"]}) == "InvalidParameterValue"
    assert send(Message=message(subject="a\r\nX-Evil: 1")) == "InvalidParameterValue"
    assert send(ConfigurationSetName="missing") == "ConfigurationSetDoesNotExist"
    assert send(SourceArn="arn:aws:ses:us-east-1:111111111111:identity/x.io") == "NotImplementedException"
    assert send(ReturnPath="bounces@unknown.io") == "MessageRejected"
    assert mailbox(sandbox) == []


# verifies(L2): aws/ses:SendRawEmail
def test_v1_raw(sandbox):
    ses = client(sandbox, "ses")
    ses.verify_email_identity(EmailAddress="app@example.com")
    mime = EmailMessage()
    mime["From"] = "app@example.com"
    mime["To"] = "a@x.io"
    mime["Bcc"] = "b@x.io"
    mime["Subject"] = "Report für dich"
    mime.set_content("see attached")
    mime.add_attachment(b"col\n1\n", maintype="text", subtype="csv", filename="r.csv")
    ses.send_raw_email(RawMessage={"Data": mime.as_bytes()})
    ses.send_raw_email(Source="app@example.com", Destinations=["only@x.io"], RawMessage={"Data": mime.as_bytes()})
    first, second = mailbox(sandbox)
    assert first["subject"] == "Report für dich" and first["text"].strip() == "see attached"
    assert (first["to"], first["bcc"]) == (["a@x.io"], ["b@x.io"])
    assert first["attachments"][0]["filename"] == "r.csv" and first["attachments"][0]["size"] == 6
    assert first["raw"]
    assert second["to"] == ["only@x.io"] and second["bcc"] == []

    mime.replace_header("From", "intruder@other.io")
    with pytest.raises(ClientError) as e:
        ses.send_raw_email(Source="app@example.com", RawMessage={"Data": mime.as_bytes()})
    assert code(e) == "MessageRejected"
    for bad in [b"no headers here", b"From: app@example.com\r\nContent-Type: multipart/mixed\r\n\r\nx",
                b"Subject: s\r\n\r\nno sender"]:
        with pytest.raises(ClientError) as e:
            ses.send_raw_email(RawMessage={"Data": bad})
        assert code(e) == "InvalidParameterValue"


# verifies(L2): aws/ses:CreateTemplate,GetTemplate,UpdateTemplate,DeleteTemplate,ListTemplates
# verifies(L2): aws/ses:TestRenderTemplate,SendTemplatedEmail,SendBulkTemplatedEmail
def test_v1_templates(sandbox):
    ses = client(sandbox, "ses")
    ses.verify_email_identity(EmailAddress="app@example.com")
    template = {"TemplateName": "welcome", "SubjectPart": "Hi {{name}}", "TextPart": "{{name}} of {{org.name}}"}
    ses.create_template(Template=template)
    with pytest.raises(ClientError) as e:
        ses.create_template(Template=template)
    assert code(e) == "AlreadyExists"
    with pytest.raises(ClientError) as e:
        ses.create_template(Template={"TemplateName": "block", "SubjectPart": "{{#if a}}x{{/if}}"})
    assert code(e) == "InvalidTemplate"
    ses.update_template(Template={**template, "HtmlPart": "<b>{{name}}</b>"})
    assert ses.get_template(TemplateName="welcome")["Template"]["HtmlPart"] == "<b>{{name}}</b>"
    assert [t["Name"] for t in ses.list_templates()["TemplatesMetadata"]] == ["welcome"]
    data = json.dumps({"name": "<Ann>", "org": {"name": "Acme"}})
    assert "Hi <Ann>" in ses.test_render_template(TemplateName="welcome", TemplateData=data)["RenderedTemplate"]

    ses.send_templated_email(Source="app@example.com", Destination={"ToAddresses": ["a@x.io"]},
                             Template="welcome", TemplateData=data)
    # A missing value is accepted and then dropped, as SES does.
    ses.send_templated_email(Source="app@example.com", Destination={"ToAddresses": ["a@x.io"]},
                             Template="welcome", TemplateData="{}")
    status = ses.send_bulk_templated_email(
        Source="app@example.com", Template="welcome", DefaultTemplateData=json.dumps({"org": {"name": "Acme"}}),
        Destinations=[{"Destination": {"ToAddresses": ["b@x.io"]},
                       "ReplacementTemplateData": json.dumps({"name": "Bo"})}])["Status"]
    assert status[0]["Status"] == "Success"
    rendered, dropped, bulk = mailbox(sandbox)
    assert rendered["subject"] == "Hi <Ann>" and rendered["text"] == "<Ann> of Acme"
    assert rendered["html"] == "<b>&lt;Ann&gt;</b>"
    assert dropped["recipients"][0]["outcome"] == "failed"
    assert bulk["text"] == "Bo of Acme"

    with pytest.raises(ClientError) as e:
        ses.send_templated_email(Source="app@example.com", Destination={"ToAddresses": ["a@x.io"]},
                                 Template="nope", TemplateData="{}")
    assert code(e) == "TemplateDoesNotExist"
    ses.delete_template(TemplateName="welcome")
    assert ses.list_templates()["TemplatesMetadata"] == []


# verifies(L2): aws/sesv2:CreateEmailIdentity,GetEmailIdentity,ListEmailIdentities,DeleteEmailIdentity
# The `Get` routes are what the oldest supported SDK calls.
# verifies(L2): aws/sesv2:ListEmailIdentitiesGet,ListConfigurationSetsGet
# verifies(L2): aws/sesv2:SendEmail,GetAccount,TagResource,UntagResource,ListTagsForResource
def test_v2_identities_and_send(sandbox):
    ses = client(sandbox, "sesv2")
    simple = {"Simple": {**message(), "Headers": [{"Name": "X-App", "Value": "one"}]}}
    with pytest.raises(ClientError) as e:
        ses.send_email(FromEmailAddress="app@example.com", Destination={"ToAddresses": ["a@x.io"]}, Content=simple)
    assert code(e) == "MessageRejected"
    created = ses.create_email_identity(EmailIdentity="app@example.com", Tags=[{"Key": "a", "Value": "1"}])
    assert created["IdentityType"] == "EMAIL_ADDRESS" and created["VerifiedForSendingStatus"]
    assert len(ses.create_email_identity(EmailIdentity="corp.test")["DkimAttributes"]["Tokens"]) == 3
    with pytest.raises(ClientError) as e:
        ses.create_email_identity(EmailIdentity="corp.test")
    assert code(e) == "AlreadyExistsException"
    with pytest.raises(ClientError) as e:
        ses.create_email_identity(EmailIdentity="other.test",
                                  DkimSigningAttributes={"DomainSigningSelector": "s", "DomainSigningPrivateKey": "k"})
    assert code(e) == "NotImplementedException"
    names = {i["IdentityName"] for i in ses.list_email_identities()["EmailIdentities"]}
    assert names == {"app@example.com", "corp.test"}

    arn = f"arn:aws:ses:us-east-1:{ACCOUNT}:identity/app@example.com"
    ses.tag_resource(ResourceArn=arn, Tags=[{"Key": "b", "Value": "2"}])
    ses.untag_resource(ResourceArn=arn, TagKeys=["a"])
    assert ses.list_tags_for_resource(ResourceArn=arn)["Tags"] == [{"Key": "b", "Value": "2"}]
    got = ses.get_email_identity(EmailIdentity="app@example.com")
    assert got["VerifiedForSendingStatus"] and got["Tags"] == [{"Key": "b", "Value": "2"}]
    assert ses.get_account()["ProductionAccessEnabled"]

    sent = ses.send_email(FromEmailAddress="app@example.com", Destination={"ToAddresses": ["a@x.io"]},
                          Content=simple, EmailTags=[{"Name": "k", "Value": "v"}])
    mime = EmailMessage()
    mime["From"], mime["To"], mime["Subject"] = "app@example.com", "raw@x.io", "raw one"
    mime.set_content("body")
    ses.send_email(Content={"Raw": {"Data": mime.as_bytes()}})
    first, raw = mailbox(sandbox)
    assert first["id"] == sent["MessageId"] and first["headers"] == [{"name": "X-App", "value": "one"}]
    assert raw["to"] == ["raw@x.io"] and raw["subject"] == "raw one"
    with pytest.raises(ClientError) as e:
        ses.send_email(FromEmailAddress="app@example.com", Destination={"ToAddresses": ["a@x.io"]}, Content={})
    assert code(e) == "BadRequestException"

    ses.delete_email_identity(EmailIdentity="app@example.com")
    with pytest.raises(ClientError) as e:
        ses.get_email_identity(EmailIdentity="app@example.com")
    assert code(e) == "NotFoundException"


# verifies(L2): aws/sesv2:CreateEmailTemplate,GetEmailTemplate,UpdateEmailTemplate,DeleteEmailTemplate
# verifies(L2): aws/sesv2:ListEmailTemplates,TestRenderEmailTemplate
# verifies(L2): aws/sesv2:PutSuppressedDestination,GetSuppressedDestination,ListSuppressedDestinations
# verifies(L2): aws/sesv2:DeleteSuppressedDestination
def test_v2_templates_and_suppression(sandbox):
    ses = client(sandbox, "sesv2")
    ses.create_email_identity(EmailIdentity="app@example.com")
    ses.create_email_template(TemplateName="t", TemplateContent={"Subject": "Code {{code}}", "Text": "{{code}}"})
    ses.update_email_template(TemplateName="t", TemplateContent={"Subject": "Pin {{code}}", "Text": "{{code}}"})
    assert ses.get_email_template(TemplateName="t")["TemplateContent"]["Subject"] == "Pin {{code}}"
    assert ses.list_email_templates()["TemplatesMetadata"][0]["TemplateName"] == "t"
    rendered = ses.test_render_email_template(TemplateName="t", TemplateData='{"code": 42}')["RenderedTemplate"]
    assert "Pin 42" in rendered

    ses.put_suppressed_destination(EmailAddress="gone@x.io", Reason="BOUNCE")
    assert ses.get_suppressed_destination(EmailAddress="gone@x.io")["SuppressedDestination"]["Reason"] == "BOUNCE"
    assert len(ses.list_suppressed_destinations()["SuppressedDestinationSummaries"]) == 1
    assert ses.list_suppressed_destinations(Reasons=["COMPLAINT"])["SuppressedDestinationSummaries"] == []
    for content in [{"TemplateName": "t", "TemplateData": '{"code": 7}'},
                    {"TemplateContent": {"Subject": "inline {{code}}"}, "TemplateData": '{"code": 8}'}]:
        ses.send_email(FromEmailAddress="app@example.com", Destination={"ToAddresses": ["gone@x.io"]},
                       Content={"Template": content})
    named, inline = mailbox(sandbox)
    assert (named["subject"], inline["subject"]) == ("Pin 7", "inline 8")
    assert named["recipients"] == [{"address": "gone@x.io", "outcome": "suppressed"}]
    ses.delete_suppressed_destination(EmailAddress="gone@x.io")
    ses.delete_email_template(TemplateName="t")
    with pytest.raises(ClientError) as e:
        ses.get_email_template(TemplateName="t")
    assert code(e) == "NotFoundException"


# verifies(L2): aws/sesv2:CreateConfigurationSet,GetConfigurationSet,ListConfigurationSets
# verifies(L2): aws/sesv2:DeleteConfigurationSet,CreateConfigurationSetEventDestination
# verifies(L2): aws/sesv2:GetConfigurationSetEventDestinations,UpdateConfigurationSetEventDestination
# verifies(L2): aws/sesv2:DeleteConfigurationSetEventDestination
def test_v2_bounce_reaches_sqs_through_sns(sandbox):
    ses, sns, sqs = (client(sandbox, s) for s in ("sesv2", "sns", "sqs"))
    ses.create_email_identity(EmailIdentity="app@example.com")
    topic = sns.create_topic(Name="mail-events")["TopicArn"]
    queue = sqs.create_queue(QueueName="mail-events")["QueueUrl"]
    arn = sqs.get_queue_attributes(QueueUrl=queue, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]
    sns.subscribe(TopicArn=topic, Protocol="sqs", Endpoint=arn)

    ses.create_configuration_set(ConfigurationSetName="cs")
    assert ses.get_configuration_set(ConfigurationSetName="cs")["SendingOptions"]["SendingEnabled"]
    assert ses.list_configuration_sets()["ConfigurationSets"] == ["cs"]
    ses.create_configuration_set_event_destination(
        ConfigurationSetName="cs", EventDestinationName="d",
        EventDestination={"Enabled": True, "MatchingEventTypes": ["DELIVERY"], "SnsDestination": {"TopicArn": topic}})
    ses.update_configuration_set_event_destination(
        ConfigurationSetName="cs", EventDestinationName="d",
        EventDestination={"Enabled": True, "MatchingEventTypes": ["BOUNCE", "COMPLAINT"],
                          "SnsDestination": {"TopicArn": topic}})
    got = ses.get_configuration_set_event_destinations(ConfigurationSetName="cs")["EventDestinations"]
    assert got[0]["MatchingEventTypes"] == ["BOUNCE", "COMPLAINT"]
    with pytest.raises(ClientError) as e:
        ses.create_configuration_set_event_destination(
            ConfigurationSetName="cs", EventDestinationName="clicks",
            EventDestination={"MatchingEventTypes": ["CLICK"], "SnsDestination": {"TopicArn": topic}})
    assert code(e) == "NotImplementedException"

    sent = ses.send_email(
        FromEmailAddress="app@example.com", ConfigurationSetName="cs", Content={"Simple": message()},
        Destination={"ToAddresses": ["bounce@simulator.amazonses.com", "complaint+x@simulator.amazonses.com",
                                     "success@simulator.amazonses.com"]})
    events = {}
    for _ in range(20):
        for m in sqs.receive_message(QueueUrl=queue, MaxNumberOfMessages=10, WaitTimeSeconds=1).get("Messages", []):
            event = json.loads(json.loads(m["Body"])["Message"])
            events[event["eventType"]] = event
        if len(events) >= 2:
            break
    assert set(events) == {"Bounce", "Complaint"}
    assert events["Bounce"]["mail"]["messageId"] == sent["MessageId"]
    assert events["Bounce"]["bounce"]["bouncedRecipients"][0]["emailAddress"] == "bounce@simulator.amazonses.com"
    outcomes = [r["outcome"] for r in mailbox(sandbox)[0]["recipients"]]
    assert outcomes == ["bounced", "complained", "delivered"]

    ses.delete_configuration_set_event_destination(ConfigurationSetName="cs", EventDestinationName="d")
    ses.delete_configuration_set(ConfigurationSetName="cs")
    with pytest.raises(ClientError) as e:
        ses.get_configuration_set(ConfigurationSetName="cs")
    assert code(e) == "NotFoundException"


@pytest.fixture(scope="module")
def enforced():
    yield from start({"MCLE_IAM": "enforce"})


def test_iam_is_evaluated_on_the_identity(enforced):
    def make(service, key="test", secret="test"):
        return boto3.client(service, endpoint_url=enforced, region_name="us-east-1", aws_access_key_id=key,
                            aws_secret_access_key=secret)

    make("ses").verify_email_identity(EmailAddress="app@example.com")
    make("ses").verify_email_identity(EmailAddress="other@example.com")
    iam = make("iam")
    iam.create_user(UserName="mailer")
    iam.put_user_policy(UserName="mailer", PolicyName="p", PolicyDocument=json.dumps(
        {"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "ses:SendEmail",
         "Resource": f"arn:aws:ses:us-east-1:{ACCOUNT}:identity/app@example.com"}]}))
    key = iam.create_access_key(UserName="mailer")["AccessKey"]
    for service, send in [
        ("ses", lambda c, who: c.send_email(Source=who, Destination={"ToAddresses": ["a@x.io"]},
                                            Message=message())),
        ("sesv2", lambda c, who: c.send_email(FromEmailAddress=who, Destination={"ToAddresses": ["a@x.io"]},
                                              Content={"Simple": message()})),
    ]:
        mailer = make(service, key["AccessKeyId"], key["SecretAccessKey"])
        send(mailer, "app@example.com")
        with pytest.raises(ClientError) as e:
            send(mailer, "other@example.com")
        assert code(e) in ("AccessDenied", "AccessDeniedException")
