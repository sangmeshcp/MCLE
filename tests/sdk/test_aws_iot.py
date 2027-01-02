# verifies(L2): aws/iot: CreateThing, DescribeThing, UpdateThing, DeleteThing, ListThings
# verifies(L2): aws/iot: CreateThingType, DescribeThingType, ListThingTypes, UpdateThingType, DeprecateThingType, DeleteThingType
# verifies(L2): aws/iot: CreateThingGroup, DescribeThingGroup, UpdateThingGroup, DeleteThingGroup, ListThingGroups
# verifies(L2): aws/iot: AddThingToThingGroup, RemoveThingFromThingGroup, UpdateThingGroupsForThing, ListThingGroupsForThing, ListThingsInThingGroup
# verifies(L2): aws/iot: CreateBillingGroup, DescribeBillingGroup, UpdateBillingGroup, DeleteBillingGroup, ListBillingGroups
# verifies(L2): aws/iot: AddThingToBillingGroup, RemoveThingFromBillingGroup, ListThingsInBillingGroup
# verifies(L2): aws/iot: CreateKeysAndCertificate, CreateCertificateFromCsr, RegisterCertificate, RegisterCertificateWithoutCA
# verifies(L2): aws/iot: GetRegistrationCode, DeleteRegistrationCode, RegisterCACertificate, DescribeCACertificate
# verifies(L2): aws/iot: ListCACertificates, UpdateCACertificate, DeleteCACertificate, ListCertificatesByCA
# verifies(L2): aws/iot: DescribeCertificate, ListCertificates, UpdateCertificate, DeleteCertificate
# verifies(L2): aws/iot: CreatePolicy, GetPolicy, DeletePolicy, ListPolicies, CreatePolicyVersion, GetPolicyVersion, ListPolicyVersions
# verifies(L2): aws/iot: DeletePolicyVersion, SetDefaultPolicyVersion, AttachPolicy, DetachPolicy, ListAttachedPolicies, ListTargetsForPolicy
# verifies(L2): aws/iot: AttachPrincipalPolicy, DetachPrincipalPolicy, ListPrincipalPolicies, ListPolicyPrincipals
# verifies(L2): aws/iot: AttachThingPrincipal, DetachThingPrincipal, ListThingPrincipals, ListThingPrincipalsV2, ListPrincipalThings
# verifies(L2): aws/iot: CreateTopicRule, GetTopicRule, ListTopicRules, ReplaceTopicRule, DeleteTopicRule, EnableTopicRule, DisableTopicRule
# verifies(L2): aws/iot: CreateJob, DescribeJob, GetJobDocument, UpdateJob, CancelJob, DeleteJob, ListJobs
# verifies(L2): aws/iot: DescribeJobExecution, ListJobExecutionsForJob, ListJobExecutionsForThing, CancelJobExecution, DeleteJobExecution
# verifies(L2): aws/iot: DescribeEndpoint, TagResource, UntagResource, ListTagsForResource
# verifies(L2): aws/iotdata: GetThingShadow, UpdateThingShadow, DeleteThingShadow, ListNamedShadowsForThing
# verifies(L2): aws/iotdata: Publish, GetRetainedMessage, ListRetainedMessages
import io
import json
import time
import urllib.request
import zipfile

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

from conftest import start as start_server

ROLE = "arn:aws:iam::000000000000:role/rules"


def client(sandbox, name, endpoint=None):
    url, sb = sandbox
    return boto3.client(name, endpoint_url=endpoint or url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x",
                        config=Config(retries={"max_attempts": 1}))


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_things_types_and_groups(sandbox):
    iot = client(sandbox, "iot")
    iot.create_thing_type(thingTypeName="sensor", thingTypeProperties={"searchableAttributes": ["site"]},
                          tags=[{"Key": "a", "Value": "1"}])
    arn = iot.create_thing(thingName="t1", thingTypeName="sensor",
                           attributePayload={"attributes": {"site": "north"}})["thingArn"]
    assert arn == "arn:aws:iot:us-east-1:000000000000:thing/t1"
    iot.create_thing(thingName="t2")
    assert code(iot.create_thing, thingName="t1") == "ResourceAlreadyExistsException"
    iot.update_thing(thingName="t1", attributePayload={"attributes": {"floor": "2"}, "merge": True},
                     expectedVersion=1)
    d = iot.describe_thing(thingName="t1")
    assert d["attributes"] == {"site": "north", "floor": "2"} and d["version"] == 2
    assert code(iot.update_thing, thingName="t1", expectedVersion=1) == "VersionConflictException"
    assert [t["thingName"] for t in iot.list_things(attributeName="site", attributeValue="north")["things"]] == ["t1"]
    first = iot.list_things(maxResults=1)
    assert len(iot.list_things(maxResults=1, nextToken=first["nextToken"])["things"]) == 1

    iot.create_thing_group(thingGroupName="fleet")
    iot.create_thing_group(thingGroupName="north", parentGroupName="fleet",
                           thingGroupProperties={"thingGroupDescription": "n"})
    d = iot.describe_thing_group(thingGroupName="north")
    assert d["thingGroupMetadata"]["rootToParentThingGroups"][0]["groupName"] == "fleet"
    iot.update_thing_group(thingGroupName="north", thingGroupProperties={"thingGroupDescription": "m"})
    assert [g["groupName"] for g in iot.list_thing_groups(parentGroup="fleet")["thingGroups"]] == ["north"]
    iot.add_thing_to_thing_group(thingGroupName="north", thingName="t1")
    assert iot.list_things_in_thing_group(thingGroupName="fleet", recursive=True)["things"] == ["t1"]
    assert iot.list_thing_groups_for_thing(thingName="t1")["thingGroups"][0]["groupName"] == "north"
    iot.update_thing_groups_for_thing(thingName="t2", thingGroupsToAdd=["north"])
    iot.remove_thing_from_thing_group(thingGroupName="north", thingName="t2")
    assert code(iot.delete_thing_group, thingGroupName="fleet") == "InvalidRequestException"
    iot.delete_thing_group(thingGroupName="north")
    assert iot.list_thing_groups_for_thing(thingName="t1")["thingGroups"] == []

    iot.create_billing_group(billingGroupName="b", billingGroupProperties={"billingGroupDescription": "x"})
    iot.update_billing_group(billingGroupName="b", billingGroupProperties={"billingGroupDescription": "y"})
    assert iot.describe_billing_group(billingGroupName="b")["billingGroupProperties"]["billingGroupDescription"] == "y"
    assert iot.list_billing_groups()["billingGroups"][0]["groupName"] == "b"
    iot.add_thing_to_billing_group(billingGroupName="b", thingName="t1")
    assert iot.list_things_in_billing_group(billingGroupName="b")["things"] == ["t1"]
    assert code(iot.delete_billing_group, billingGroupName="b") == "InvalidRequestException"
    iot.remove_thing_from_billing_group(billingGroupName="b", thingName="t1")
    iot.delete_billing_group(billingGroupName="b")

    type_arn = iot.describe_thing_type(thingTypeName="sensor")["thingTypeArn"]
    iot.tag_resource(resourceArn=type_arn, tags=[{"Key": "b", "Value": "2"}])
    iot.untag_resource(resourceArn=type_arn, tagKeys=["a"])
    assert iot.list_tags_for_resource(resourceArn=type_arn)["tags"] == [{"Key": "b", "Value": "2"}]
    iot.update_thing_type(thingTypeName="sensor", thingTypeProperties={"thingTypeDescription": "s"})
    assert iot.list_thing_types()["thingTypes"][0]["thingTypeProperties"]["thingTypeDescription"] == "s"
    assert code(iot.delete_thing_type, thingTypeName="sensor") == "InvalidRequestException"
    iot.deprecate_thing_type(thingTypeName="sensor")
    assert code(iot.create_thing, thingName="t3", thingTypeName="sensor") == "InvalidRequestException"
    assert code(iot.delete_thing_type, thingTypeName="sensor") == "InvalidRequestException"
    iot.delete_thing(thingName="t1")
    iot.delete_thing(thingName="t1")
    assert code(iot.describe_thing, thingName="t1") == "ResourceNotFoundException"


@pytest.fixture
def frozen():
    yield from start_server({"MCLE_CLOCK": "fixed:2030-01-01T00:00:00Z"})


def test_a_deprecated_type_is_deleted_five_minutes_later(frozen):
    iot = client((frozen, {"access_key": "test"}), "iot")
    iot.create_thing_type(thingTypeName="old")
    iot.deprecate_thing_type(thingTypeName="old")
    urllib.request.urlopen(urllib.request.Request(f"{frozen}/_mcle/clock/advance", method="POST",
                                                  data=b'{"ms": 301000}'))
    iot.delete_thing_type(thingTypeName="old")
    assert iot.list_thing_types()["thingTypes"] == []


def document(effect="Allow"):
    return json.dumps({"Version": "2012-10-17", "Statement": [
        {"Effect": effect, "Action": "iot:Connect", "Resource": "*"}]})


def test_certificates_policies_and_principals(sandbox):
    iot = client(sandbox, "iot")
    made = iot.create_keys_and_certificate(setAsActive=True)
    assert "BEGIN CERTIFICATE" in made["certificatePem"] and "PRIVATE KEY" in made["keyPair"]["PrivateKey"]
    cert, arn = made["certificateId"], made["certificateArn"]
    assert len(cert) == 64
    from cryptography import x509
    from cryptography.hazmat.primitives import hashes, serialization
    from cryptography.hazmat.primitives.asymmetric import rsa
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    csr = x509.CertificateSigningRequestBuilder().subject_name(x509.Name(
        [x509.NameAttribute(x509.oid.NameOID.COMMON_NAME, "device")])).sign(key, hashes.SHA256())
    signed = iot.create_certificate_from_csr(
        certificateSigningRequest=csr.public_bytes(serialization.Encoding.PEM).decode())
    issued = x509.load_pem_x509_certificate(signed["certificatePem"].encode())
    assert issued.public_key().public_numbers() == key.public_key().public_numbers()
    iot.delete_certificate(certificateId=signed["certificateId"])
    other = iot.register_certificate_without_ca(certificatePem=signed["certificatePem"], status="INACTIVE")
    assert other["certificateId"] == signed["certificateId"]
    iot.delete_certificate(certificateId=other["certificateId"])
    assert code(iot.register_certificate, certificatePem=signed["certificatePem"]) == "CertificateValidationException"
    iot.register_certificate_without_ca(certificatePem=signed["certificatePem"], status="INACTIVE")
    assert iot.describe_certificate(certificateId=cert)["certificateDescription"]["status"] == "ACTIVE"
    assert len(iot.list_certificates(pageSize=10)["certificates"]) == 2

    iot.create_policy(policyName="p", policyDocument=document())
    assert code(iot.create_policy, policyName="bad", policyDocument="{}") == "MalformedPolicyException"
    iot.create_policy_version(policyName="p", policyDocument=document("Deny"), setAsDefault=True)
    assert iot.get_policy(policyName="p")["defaultVersionId"] == "2"
    assert iot.get_policy_version(policyName="p", policyVersionId="1")["isDefaultVersion"] is False
    assert len(iot.list_policy_versions(policyName="p")["policyVersions"]) == 2
    assert code(iot.delete_policy_version, policyName="p", policyVersionId="2") == "DeleteConflictException"
    iot.set_default_policy_version(policyName="p", policyVersionId="1")
    iot.delete_policy_version(policyName="p", policyVersionId="2")
    iot.attach_policy(policyName="p", target=arn)
    assert iot.list_attached_policies(target=arn)["policies"][0]["policyName"] == "p"
    assert iot.list_targets_for_policy(policyName="p")["targets"] == [arn]
    assert iot.list_principal_policies(principal=arn)["policies"][0]["policyName"] == "p"
    assert iot.list_policy_principals(policyName="p")["principals"] == [arn]
    assert code(iot.delete_policy, policyName="p") == "DeleteConflictException"
    iot.detach_policy(policyName="p", target=arn)
    iot.attach_principal_policy(policyName="p", principal=arn)
    iot.detach_principal_policy(policyName="p", principal=arn)
    assert [p["policyName"] for p in iot.list_policies()["policies"]] == ["p"]
    iot.delete_policy(policyName="p")

    iot.create_thing(thingName="t")
    iot.attach_thing_principal(thingName="t", principal=arn)
    assert iot.list_thing_principals(thingName="t")["principals"] == [arn]
    assert iot.list_thing_principals_v2(thingName="t")["thingPrincipalObjects"][0]["principal"] == arn
    assert iot.list_principal_things(principal=arn)["things"] == ["t"]
    assert code(iot.delete_thing, thingName="t") == "InvalidRequestException"
    assert code(iot.delete_certificate, certificateId=cert) == "CertificateStateException"
    iot.update_certificate(certificateId=cert, newStatus="INACTIVE")
    assert code(iot.delete_certificate, certificateId=cert) == "DeleteConflictException"
    iot.detach_thing_principal(thingName="t", principal=arn)
    iot.delete_certificate(certificateId=cert)


def test_jobs(sandbox):
    iot = client(sandbox, "iot")
    thing = iot.create_thing(thingName="t1")["thingArn"]
    group = iot.create_thing_group(thingGroupName="g")["thingGroupArn"]
    iot.create_job(jobId="j", targets=[thing, group], document='{"op": "reboot"}', targetSelection="CONTINUOUS")
    assert json.loads(iot.get_job_document(jobId="j")["document"]) == {"op": "reboot"}
    iot.create_thing(thingName="t2")
    iot.add_thing_to_thing_group(thingGroupName="g", thingName="t2")
    assert iot.describe_job(jobId="j")["job"]["jobProcessDetails"]["numberOfQueuedThings"] == 2
    assert len(iot.list_job_executions_for_job(jobId="j")["executionSummaries"]) == 2
    assert iot.list_job_executions_for_thing(thingName="t2")["executionSummaries"][0]["jobId"] == "j"
    assert iot.describe_job_execution(jobId="j", thingName="t1")["execution"]["status"] == "QUEUED"
    iot.cancel_job_execution(jobId="j", thingName="t1")
    assert code(iot.cancel_job_execution, jobId="j", thingName="t1") == "InvalidStateTransitionException"
    assert code(iot.delete_job_execution, jobId="j", thingName="t2", executionNumber=1) \
        == "InvalidStateTransitionException"
    iot.delete_job_execution(jobId="j", thingName="t1", executionNumber=1)
    iot.update_job(jobId="j", description="d")
    assert iot.list_jobs(status="IN_PROGRESS")["jobs"][0]["jobId"] == "j"
    assert code(iot.delete_job, jobId="j") == "InvalidStateTransitionException"
    iot.cancel_job(jobId="j", reasonCode="r")
    assert iot.describe_job(jobId="j")["job"]["status"] == "CANCELED"
    iot.delete_job(jobId="j")
    assert code(iot.create_job, jobId="k", targets=[thing], document="{}", timeoutConfig={
        "inProgressTimeoutInMinutes": 1}) == "InvalidRequestException"


def eventually(get, seconds=10):
    deadline = time.time() + seconds
    while True:
        value = get()
        if value:
            return value
        assert time.time() < deadline
        time.sleep(0.05)


def messages(sqs, url):
    def take():
        got = sqs.receive_message(QueueUrl=url, MaxNumberOfMessages=10).get("Messages", [])
        for m in got:
            sqs.delete_message(QueueUrl=url, ReceiptHandle=m["ReceiptHandle"])
        return [m["Body"] for m in got]
    return eventually(take)


def function(sandbox, out):
    """A function that leaves each event in the file `out`: local functions run on this machine."""
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        z.writestr("app.py", "import json, os\ndef handler(e, c):\n"
                             "    open(os.environ['OUT'], 'a').write(json.dumps(e) + '\\n')\n")
    return client(sandbox, "lambda").create_function(
        FunctionName="on-message", Runtime="python3.12", Role=ROLE, Handler="app.handler",
        Code={"ZipFile": buf.getvalue()}, Environment={"Variables": {"OUT": str(out)}})["FunctionArn"]


def written(out):
    return eventually(lambda: out.exists() and [json.loads(line) for line in out.read_text().splitlines()])


def test_rules_deliver_what_is_published(sandbox, tmp_path):
    iot, data = client(sandbox, "iot"), client(sandbox, "iot-data")
    sqs, sns, s3, kinesis = (client(sandbox, n) for n in ("sqs", "sns", "s3", "kinesis"))
    q = sqs.create_queue(QueueName="direct")["QueueUrl"]
    via_sns = sqs.create_queue(QueueName="via-sns")["QueueUrl"]
    errors = sqs.create_queue(QueueName="errors")["QueueUrl"]
    topic = sns.create_topic(Name="alerts")["TopicArn"]
    sns.subscribe(TopicArn=topic, Protocol="sqs", Endpoint="arn:aws:sqs:us-east-1:000000000000:via-sns",
                  Attributes={"RawMessageDelivery": "true"})
    s3.create_bucket(Bucket="readings")
    kinesis.create_stream(StreamName="stream", ShardCount=1)
    iot.create_topic_rule(ruleName="fan_out", topicRulePayload={
        "sql": "SELECT temperature, topic(2) AS device FROM 'sensors/+' WHERE temperature > 20",
        "actions": [
            {"sqs": {"roleArn": ROLE, "queueUrl": q}},
            {"sns": {"roleArn": ROLE, "targetArn": topic}},
            {"s3": {"roleArn": ROLE, "bucketName": "readings", "key": "${topic(2)}.json"}},
            {"kinesis": {"roleArn": ROLE, "streamName": "stream", "partitionKey": "${topic(2)}"}},
            {"lambda": {"functionArn": function(sandbox, tmp_path / "events")}},
            {"republish": {"roleArn": ROLE, "topic": "hot/${topic(2)}"}},
        ]}, tags="a=1")
    iot.create_topic_rule(ruleName="republished", topicRulePayload={
        "sql": "SELECT * FROM 'hot/#'",
        "actions": [{"sqs": {"roleArn": ROLE, "queueUrl": errors + "-missing"}}],
        "errorAction": {"sqs": {"roleArn": ROLE, "queueUrl": errors}}})
    rule = iot.get_topic_rule(ruleName="fan_out")["rule"]
    assert rule["sql"].startswith("SELECT temperature") and len(rule["actions"]) == 6
    assert iot.list_tags_for_resource(
        resourceArn=iot.get_topic_rule(ruleName="fan_out")["ruleArn"])["tags"] == [{"Key": "a", "Value": "1"}]
    assert [r["ruleName"] for r in iot.list_topic_rules(topic="hot/#")["rules"]] == ["republished"]

    data.publish(topic="sensors/d1", qos=1, payload=json.dumps({"temperature": 5}))
    data.publish(topic="sensors/d1", qos=1, payload=json.dumps({"temperature": 25, "x": 1}))
    wanted = {"temperature": 25, "device": "d1"}
    assert [json.loads(m) for m in messages(sqs, q)] == [wanted]
    assert [json.loads(m) for m in messages(sqs, via_sns)] == [wanted]
    body = eventually(lambda: s3.list_objects_v2(Bucket="readings").get("Contents"))
    assert body[0]["Key"] == "d1.json"
    assert json.loads(s3.get_object(Bucket="readings", Key="d1.json")["Body"].read()) == wanted
    shard = kinesis.list_shards(StreamName="stream")["Shards"][0]["ShardId"]
    at = kinesis.get_shard_iterator(StreamName="stream", ShardId=shard,
                                    ShardIteratorType="TRIM_HORIZON")["ShardIterator"]
    records = eventually(lambda: kinesis.get_records(ShardIterator=at)["Records"])
    assert records[0]["PartitionKey"] == "d1" and json.loads(records[0]["Data"]) == wanted
    assert written(tmp_path / "events") == [wanted]
    failure = json.loads(messages(sqs, errors)[0])
    assert failure["ruleName"] == "republished" and failure["failures"][0]["failedAction"] == "SqsAction"

    iot.disable_topic_rule(ruleName="fan_out")
    assert iot.get_topic_rule(ruleName="fan_out")["rule"]["ruleDisabled"] is True
    iot.enable_topic_rule(ruleName="fan_out")
    iot.replace_topic_rule(ruleName="fan_out", topicRulePayload={
        "sql": "SELECT * FROM 'other'", "actions": [{"sqs": {"roleArn": ROLE, "queueUrl": q}}]})
    data.publish(topic="other", payload=b"not json")
    assert messages(sqs, q) == ["not json"]
    iot.delete_topic_rule(ruleName="fan_out")
    assert code(iot.get_topic_rule, ruleName="fan_out") == "ResourceNotFoundException"
    assert code(iot.create_topic_rule, ruleName="x", topicRulePayload={
        "sql": "SELECT CASE a WHEN 1 THEN 2 END FROM 'x'", "actions": []}) == "SqlParseException"
    assert code(iot.create_topic_rule, ruleName="x", topicRulePayload={
        "sql": "SELECT * FROM 'x'",
        "actions": [{"cloudwatchAlarm": {"roleArn": ROLE, "alarmName": "a", "stateReason": "r",
                                         "stateValue": "OK"}}]}) == "InvalidRequestException"


def test_shadows_and_retained_messages(sandbox):
    iot = client(sandbox, "iot")
    endpoint = iot.describe_endpoint(endpointType="iot:Data-ATS")["endpointAddress"]
    data = client(sandbox, "iot-data", endpoint="http://" + endpoint)
    sqs = client(sandbox, "sqs")
    q = sqs.create_queue(QueueName="delta")["QueueUrl"]
    iot.create_topic_rule(ruleName="delta", topicRulePayload={
        "sql": "SELECT state FROM '$aws/things/+/shadow/update/delta'",
        "actions": [{"sqs": {"roleArn": ROLE, "queueUrl": q}}]})

    def read(response):
        return json.loads(response["payload"].read())

    assert code(data.get_thing_shadow, thingName="lamp") == "ResourceNotFoundException"
    first = read(data.update_thing_shadow(thingName="lamp", payload=json.dumps(
        {"state": {"desired": {"on": True, "c": {"r": 1}}}, "clientToken": "k"})))
    assert first["version"] == 1 and first["clientToken"] == "k"
    assert json.loads(messages(sqs, q)[0]) == {"state": {"on": True, "c": {"r": 1}}}
    data.publish(topic="$aws/things/lamp/shadow/update", payload=json.dumps({"state": {"reported": {"on": True}}}))
    shadow = read(data.get_thing_shadow(thingName="lamp"))
    assert shadow["state"]["delta"] == {"c": {"r": 1}} and shadow["version"] == 2
    assert "timestamp" in shadow["metadata"]["reported"]["on"]
    assert code(data.update_thing_shadow, thingName="lamp",
                payload=json.dumps({"state": {"desired": None}, "version": 1})) == "ConflictException"
    assert code(data.update_thing_shadow, thingName="lamp", payload=b"{}") == "InvalidRequestException"
    read(data.update_thing_shadow(thingName="lamp", shadowName="cfg",
                                  payload=json.dumps({"state": {"reported": {"v": 1}}})))
    assert data.list_named_shadows_for_thing(thingName="lamp")["results"] == ["cfg"]
    assert read(data.delete_thing_shadow(thingName="lamp"))["version"] == 2
    assert code(data.get_thing_shadow, thingName="lamp") == "ResourceNotFoundException"
    assert read(data.update_thing_shadow(thingName="lamp", payload=json.dumps(
        {"state": {"reported": {}}})))["version"] == 3

    data.publish(topic="home/hall/light", qos=1, retain=True, payload=b"on")
    got = data.get_retained_message(topic="home/hall/light")
    assert got["payload"] == b"on" and got["qos"] == 1
    assert data.list_retained_messages()["retainedTopics"][0]["payloadSize"] == 2
    data.publish(topic="home/hall/light", retain=True, payload=b"")
    assert data.list_retained_messages()["retainedTopics"] == []


# verifies(L2): aws/iot: GetIndexingConfiguration, UpdateIndexingConfiguration, SearchIndex
# verifies(L2): aws/iot: CreateDynamicThingGroup, UpdateDynamicThingGroup, DeleteDynamicThingGroup
def test_fleet_indexing_and_dynamic_groups(sandbox):
    iot = client(sandbox, "iot")
    iot.create_thing(thingName="s-1", attributePayload={"attributes": {"floor": "1"}})
    iot.create_thing(thingName="s-2", attributePayload={"attributes": {"floor": "5"}})
    assert code(iot.search_index, queryString="thingName:*") == "IndexNotReadyException"
    assert code(iot.create_dynamic_thing_group, thingGroupName="d",
                queryString="thingName:*") == "InvalidRequestException"
    assert code(iot.update_indexing_configuration, thingIndexingConfiguration={
        "thingIndexingMode": "REGISTRY_AND_SHADOW"}) == "InvalidRequestException"
    iot.update_indexing_configuration(thingIndexingConfiguration={"thingIndexingMode": "REGISTRY"})
    assert iot.get_indexing_configuration()["thingIndexingConfiguration"]["thingIndexingMode"] == "REGISTRY"

    def names(query):
        return [t["thingName"] for t in iot.search_index(queryString=query)["things"]]

    assert names("thingName:s-*") == ["s-1", "s-2"]
    assert names("attributes.floor>1") == ["s-2"]
    assert names("attributes.floor:[1 TO 5] AND NOT thingName:s-2") == ["s-1"]
    assert names("(thingName:s-1 OR thingName:s-2) attributes.floor<2") == ["s-1"]
    assert code(iot.search_index, queryString="colour:red") == "InvalidQueryException"

    iot.create_dynamic_thing_group(thingGroupName="high", queryString="attributes.floor>=5")
    assert iot.list_things_in_thing_group(thingGroupName="high")["things"] == ["s-2"]
    assert iot.describe_thing_group(thingGroupName="high")["queryString"] == "attributes.floor>=5"
    assert code(iot.add_thing_to_thing_group, thingGroupName="high",
                thingName="s-1") == "InvalidRequestException"
    iot.update_thing(thingName="s-1", attributePayload={"attributes": {"floor": "9"}, "merge": True})
    assert iot.list_things_in_thing_group(thingGroupName="high")["things"] == ["s-1", "s-2"]
    assert [g["groupName"] for g in iot.list_thing_groups_for_thing(thingName="s-1")["thingGroups"]] == ["high"]
    assert iot.update_dynamic_thing_group(thingGroupName="high", thingGroupProperties={},
                                          queryString="thingName:s-2")["version"] == 2
    assert iot.list_things_in_thing_group(thingGroupName="high")["things"] == ["s-2"]
    assert code(iot.delete_thing_group, thingGroupName="high") == "InvalidRequestException"
    iot.delete_dynamic_thing_group(thingGroupName="high")


# verifies(L2): aws/iot: CreateRoleAlias, DescribeRoleAlias, UpdateRoleAlias, DeleteRoleAlias, ListRoleAliases
# verifies(L2): aws/iot: CreateJobTemplate, DescribeJobTemplate, ListJobTemplates, DeleteJobTemplate
def test_role_aliases_and_job_templates(sandbox):
    iot = client(sandbox, "iot")
    arn = iot.create_role_alias(roleAlias="camera", roleArn=ROLE)["roleAliasArn"]
    assert code(iot.create_role_alias, roleAlias="camera", roleArn=ROLE) == "ResourceAlreadyExistsException"
    iot.update_role_alias(roleAlias="camera", credentialDurationSeconds=900)
    got = iot.describe_role_alias(roleAlias="camera")["roleAliasDescription"]
    assert got["roleAliasArn"] == arn and got["credentialDurationSeconds"] == 900
    assert iot.list_role_aliases()["roleAliases"] == ["camera"]
    iot.delete_role_alias(roleAlias="camera")
    assert code(iot.describe_role_alias, roleAlias="camera") == "ResourceNotFoundException"

    thing = iot.create_thing(thingName="t")["thingArn"]
    template = iot.create_job_template(jobTemplateId="reboot", description="d",
                                       document='{"op": "reboot"}')["jobTemplateArn"]
    iot.create_job(jobId="j1", targets=[thing], jobTemplateArn=template)
    assert iot.get_job_document(jobId="j1")["document"] == '{"op": "reboot"}'
    assert iot.describe_job_template(jobTemplateId="reboot")["description"] == "d"
    assert [t["jobTemplateId"] for t in iot.list_job_templates()["jobTemplates"]] == ["reboot"]
    assert code(iot.create_job_template, jobTemplateId="reboot", description="d",
                document="{}") == "ConflictException"
    iot.delete_job_template(jobTemplateId="reboot")
    assert code(iot.describe_job_template, jobTemplateId="reboot") == "ResourceNotFoundException"


def authority(common_name, issuer=None, ca=False):
    """A certificate and its key, self-signed or signed by `issuer`."""
    import datetime

    from cryptography import x509
    from cryptography.hazmat.primitives import hashes, serialization
    from cryptography.hazmat.primitives.asymmetric import rsa

    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    name = x509.Name([x509.NameAttribute(x509.oid.NameOID.COMMON_NAME, common_name)])
    now = datetime.datetime.now(datetime.timezone.utc)
    builder = (x509.CertificateBuilder().subject_name(name).public_key(key.public_key())
               .serial_number(x509.random_serial_number())
               .issuer_name(issuer[0].subject if issuer else name)
               .not_valid_before(now - datetime.timedelta(days=1))
               .not_valid_after(now + datetime.timedelta(days=30)))
    if ca:
        builder = builder.add_extension(x509.BasicConstraints(ca=True, path_length=None), critical=True)
    certificate = builder.sign(issuer[1] if issuer else key, hashes.SHA256())
    return certificate, key


def pem(pair):
    from cryptography.hazmat.primitives import serialization
    return pair[0].public_bytes(serialization.Encoding.PEM).decode()


def test_ca_certificates(sandbox):
    iot = client(sandbox, "iot")
    registration = iot.get_registration_code()["registrationCode"]
    assert len(registration) == 64 and iot.get_registration_code()["registrationCode"] == registration
    root = authority("root", ca=True)
    proof = authority(registration, issuer=root)
    wrong = authority("not-the-code", issuer=root)
    leaf = authority("not-a-ca")
    assert code(iot.register_ca_certificate, caCertificate=pem(leaf),
                verificationCertificate=pem(proof)) == "CertificateValidationException"
    assert code(iot.register_ca_certificate, caCertificate=pem(root),
                verificationCertificate=pem(wrong)) == "RegistrationCodeValidationException"
    assert code(iot.register_ca_certificate, caCertificate=pem(root),
                verificationCertificate=pem(leaf)) == "CertificateValidationException"
    made = iot.register_ca_certificate(caCertificate=pem(root), verificationCertificate=pem(proof),
                                       setAsActive=True, tags=[{"Key": "a", "Value": "1"}])
    ca = made["certificateId"]
    assert code(iot.register_ca_certificate, caCertificate=pem(root),
                verificationCertificate=pem(proof)) == "ResourceAlreadyExistsException"
    assert iot.list_tags_for_resource(resourceArn=made["certificateArn"])["tags"][0]["Key"] == "a"
    described = iot.describe_ca_certificate(certificateId=ca)["certificateDescription"]
    assert described["status"] == "ACTIVE" and described["autoRegistrationStatus"] == "DISABLE"
    assert described["certificatePem"] == pem(root)
    assert [c["certificateId"] for c in iot.list_ca_certificates()["certificates"]] == [ca]

    device = authority("device", issuer=root)
    registered = iot.register_certificate(certificatePem=pem(device), caCertificatePem=pem(root),
                                          status="ACTIVE")["certificateId"]
    assert iot.describe_certificate(certificateId=registered)["certificateDescription"]["caCertificateId"] == ca
    assert [c["certificateId"] for c in iot.list_certificates_by_ca(caCertificateId=ca)["certificates"]] == [registered]
    stranger = authority("stranger", issuer=authority("other", ca=True))
    assert code(iot.register_certificate, certificatePem=pem(stranger)) == "CertificateValidationException"

    assert code(iot.delete_ca_certificate, certificateId=ca) == "CertificateStateException"
    iot.update_ca_certificate(certificateId=ca, newStatus="INACTIVE", newAutoRegistrationStatus="ENABLE")
    described = iot.describe_ca_certificate(certificateId=ca)["certificateDescription"]
    assert described["status"] == "INACTIVE" and described["customerVersion"] == 2
    iot.delete_ca_certificate(certificateId=ca)
    assert code(iot.describe_ca_certificate, certificateId=ca) == "ResourceNotFoundException"
    iot.delete_registration_code()
    assert code(iot.delete_registration_code) == "ResourceNotFoundException"
