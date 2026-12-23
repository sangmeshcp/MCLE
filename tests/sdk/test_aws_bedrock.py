"""Bedrock and Bedrock Runtime with boto3 against the stub and scripted rules."""
import json
import uuid

import boto3
import pytest
import requests
from botocore.config import Config
from botocore.exceptions import ClientError, EventStreamError

from conftest import start

HAIKU = "anthropic.claude-3-haiku-20240307-v1:0"
SONNET = "anthropic.claude-sonnet-4-20250514-v1:0"
REGION, ACCOUNT = "us-east-1", "000000000000"
TOOL = {"tools": [{"toolSpec": {"name": "weather", "description": "d", "inputSchema": {"json": {
    "type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}}}}]}


@pytest.fixture(scope="module")
def url():
    yield from start()


@pytest.fixture(autouse=True)
def clean(url):
    yield
    requests.delete(f"{url}/_mcle/ai/rules", timeout=10).raise_for_status()
    requests.delete(f"{url}/_mcle/faults", timeout=10).raise_for_status()


def client(url, service="bedrock-runtime", region=REGION, **creds):
    creds = creds or {"aws_access_key_id": "test", "aws_secret_access_key": "test"}
    return boto3.client(service, endpoint_url=url, region_name=region,
                        config=Config(retries={"max_attempts": 1}, connect_timeout=5, read_timeout=10), **creds)


def rule(url, **body):
    requests.post(f"{url}/_mcle/ai/rules", json=body, timeout=10).raise_for_status()


def said(text):
    return [{"role": "user", "content": [{"text": text}]}]


def code(call):
    with pytest.raises(ClientError) as e:
        call()
    return e.value.response["Error"]["Code"]


# verifies(L2): aws/bedrockruntime:Converse
def test_converse(url):
    rt = client(url)
    ask = dict(modelId=HAIKU, messages=said("hello"), system=[{"text": "be brief"}])
    first = rt.converse(**ask)
    text = first["output"]["message"]["content"][0]["text"]
    assert text.startswith("stub:") and len(text) == 21
    assert first["stopReason"] == "end_turn"
    usage = first["usage"]
    assert usage["totalTokens"] == usage["inputTokens"] + usage["outputTokens"] > 0
    assert rt.converse(**ask)["output"] == first["output"]
    assert rt.converse(modelId=f"us.{HAIKU}", messages=said("hello"))["output"] != first["output"]

    cut = rt.converse(**ask, inferenceConfig={"maxTokens": 2})
    assert cut["stopReason"] == "max_tokens" and len(cut["output"]["message"]["content"][0]["text"]) == 8

    used = rt.converse(modelId=SONNET, messages=said("weather?"),
                       toolConfig={**TOOL, "toolChoice": {"any": {}}})
    call = used["output"]["message"]["content"][0]["toolUse"]
    assert used["stopReason"] == "tool_use" and call["name"] == "weather" and call["input"] == {"city": ""}
    history = said("weather?") + [used["output"]["message"], {"role": "user", "content": [
        {"toolResult": {"toolUseId": call["toolUseId"], "content": [{"json": {"t": 21}}]}}]}]
    done = rt.converse(modelId=SONNET, messages=history, toolConfig=TOOL)
    assert done["stopReason"] == "end_turn"

    shaped = rt.converse(modelId=SONNET, messages=said("json"), outputConfig={"textFormat": {
        "type": "json_schema", "structure": {"jsonSchema": {"name": "n", "schema": json.dumps(
            {"type": "object", "properties": {"ok": {"type": "boolean"}}, "required": ["ok"]})}}}})
    assert json.loads(shaped["output"]["message"]["content"][0]["text"]) == {"ok": False}


def test_converse_refuses_what_it_does_not_emulate(url):
    rt = client(url)
    assert code(lambda: rt.converse(modelId="no.such-model", messages=said("x"))) == "ValidationException"
    assert code(lambda: rt.converse(modelId="amazon.titan-embed-text-v2:0", messages=said("x"))) == "ValidationException"
    image = [{"role": "user", "content": [{"image": {"format": "png", "source": {"bytes": b"x"}}}]}]
    assert code(lambda: rt.converse(modelId=HAIKU, messages=image)) == "ValidationException"
    assert code(lambda: rt.converse(modelId=HAIKU, messages=said("x"), guardrailConfig={
        "guardrailIdentifier": "g", "guardrailVersion": "1"})) == "ValidationException"
    assert code(lambda: rt.converse(modelId=HAIKU, messages=said("x"),
                                    additionalModelRequestFields={"thinking": {}})) == "ValidationException"


# verifies(L2): aws/bedrockruntime:ConverseStream
def test_converse_stream(url):
    rt = client(url)
    events = list(rt.converse_stream(modelId=HAIKU, messages=said("hello"))["stream"])
    text = "".join(e["contentBlockDelta"]["delta"]["text"] for e in events if "contentBlockDelta" in e)
    whole = rt.converse(modelId=HAIKU, messages=said("hello"))
    assert text == whole["output"]["message"]["content"][0]["text"]
    assert [next(iter(e)) for e in events][0] == "messageStart"
    assert events[-2]["messageStop"]["stopReason"] == "end_turn"
    assert events[-1]["metadata"]["usage"] == whole["usage"]

    events = list(rt.converse_stream(modelId=HAIKU, messages=said("w"),
                                     toolConfig={**TOOL, "toolChoice": {"tool": {"name": "weather"}}})["stream"])
    start_ = next(e["contentBlockStart"] for e in events if "contentBlockStart" in e)
    assert start_["start"]["toolUse"]["name"] == "weather"
    args = "".join(e["contentBlockDelta"]["delta"]["toolUse"]["input"] for e in events if "contentBlockDelta" in e)
    assert json.loads(args) == {"city": ""}

    rule(url, contains="fail", reply="a reply that is long enough to be cut",
         error={"status": 429, "after_chunks": 2})
    seen = []
    with pytest.raises(EventStreamError) as e:
        for event in rt.converse_stream(modelId=HAIKU, messages=said("fail"))["stream"]:
            seen.append(event)
    assert e.value.response["Error"]["Code"] == "throttlingException"
    assert sum("contentBlockDelta" in s for s in seen) == 2


def test_rules_and_faults(url):
    rt = client(url)
    rule(url, model="anthropic.*", contains="weather", reply="sunny", times=1)
    ask = lambda: rt.converse(modelId=HAIKU, messages=said("the weather"))
    assert ask()["output"]["message"]["content"][0]["text"] == "sunny"
    assert ask()["output"]["message"]["content"][0]["text"].startswith("stub:")

    rule(url, content_filter=True, reply="", times=1)
    assert ask()["stopReason"] == "content_filtered"

    fault = {"service": "bedrockruntime", "op": "Converse",
             "error": {"code": "ThrottlingException", "status": 429}}
    requests.post(f"{url}/_mcle/faults", json=fault, timeout=10).raise_for_status()
    assert code(ask) == "ThrottlingException"
    requests.delete(f"{url}/_mcle/faults", timeout=10).raise_for_status()

    calls = requests.get(f"{url}/_mcle/ai/calls", timeout=10).json()["calls"]
    assert calls[-1]["model"] == HAIKU and "the weather" in json.dumps(calls[-1]["request"])
    report = requests.get(f"{url}/_mcle/report?format=json", timeout=10).json()
    outcomes = {e["outcome"] for e in report["entries"] if e["op"] == "Converse"}
    assert {"ok (stub)", "ThrottlingException"} <= outcomes


def invoke(rt, model, body):
    return json.loads(rt.invoke_model(modelId=model, body=json.dumps(body))["body"].read())


def stream(rt, model, body):
    events = rt.invoke_model_with_response_stream(modelId=model, body=json.dumps(body))["body"]
    return [json.loads(e["chunk"]["bytes"]) for e in events]


ANTHROPIC = {"anthropic_version": "bedrock-2023-05-31", "max_tokens": 100,
             "messages": [{"role": "user", "content": "hello"}]}


# verifies(L2): aws/bedrockruntime:InvokeModel
def test_invoke_model(url):
    rt = client(url)
    r = invoke(rt, HAIKU, ANTHROPIC)
    assert r["type"] == "message" and r["content"][0]["text"].startswith("stub:")
    assert r["stop_reason"] == "end_turn" and r["usage"]["input_tokens"] > 0
    tool = invoke(rt, HAIKU, {**ANTHROPIC, "tool_choice": {"type": "tool", "name": "t"}, "tools": [
        {"name": "t", "input_schema": {"type": "object"}}]})
    assert tool["content"][0]["type"] == "tool_use" and tool["stop_reason"] == "tool_use"

    titan = invoke(rt, "amazon.titan-text-express-v1", {"inputText": "hi"})
    assert titan["results"][0]["completionReason"] == "FINISH"
    llama = invoke(rt, "meta.llama3-8b-instruct-v1:0", {"prompt": "hi", "max_gen_len": 1})
    assert llama["stop_reason"] == "length"
    mistral = invoke(rt, "mistral.mistral-7b-instruct-v0:2", {"prompt": "hi"})
    assert mistral["outputs"][0]["stop_reason"] == "stop"
    nova = invoke(rt, "amazon.nova-lite-v1:0", {"messages": said("hi")})
    assert nova["output"]["message"]["content"][0]["text"].startswith("stub:")

    v = invoke(rt, "amazon.titan-embed-text-v2:0", {"inputText": "hi", "dimensions": 256})
    assert len(v["embedding"]) == 256 and abs(sum(x * x for x in v["embedding"]) - 1) < 1e-3
    assert len(invoke(rt, "amazon.titan-embed-text-v1", {"inputText": "hi"})["embedding"]) == 1536
    c = invoke(rt, "cohere.embed-english-v3", {"texts": ["a", "b"], "input_type": "search_query"})
    assert [len(e) for e in c["embeddings"]] == [1024, 1024] and c["embeddings"][0] != c["embeddings"][1]

    for model, body in [
        (HAIKU, {**ANTHROPIC, "max_tokens": 10**12}),
        (HAIKU, {**ANTHROPIC, "thinking": {"type": "enabled"}}),
        ("amazon.titan-embed-text-v2:0", {"inputText": "x", "dimensions": 10**9}),
        ("cohere.embed-english-v3", {"texts": ["x"] * 1000, "input_type": "search_query"}),
        ("cohere.command-r-v1:0", {"message": "x"}),
    ]:
        assert code(lambda: invoke(rt, model, body)) == "ValidationException", body
    # About 30,000 levels of nesting must be refused, not followed.
    deep = '{"inputText":' + "[" * 30000 + "]" * 30000 + "}"
    assert code(lambda: rt.invoke_model(modelId="amazon.titan-text-lite-v1", body=deep)) == "ValidationException"
    assert code(lambda: rt.converse(modelId=HAIKU, messages=said("x" * 5_000_000))) == "ValidationException"


# verifies(L2): aws/bedrockruntime:InvokeModelWithResponseStream
def test_invoke_model_stream(url):
    rt = client(url)
    chunks = stream(rt, HAIKU, ANTHROPIC)
    assert [c["type"] for c in chunks][:2] == ["message_start", "content_block_start"]
    assert chunks[-1]["type"] == "message_stop"
    text = "".join(c["delta"]["text"] for c in chunks if c["type"] == "content_block_delta")
    assert text == invoke(rt, HAIKU, ANTHROPIC)["content"][0]["text"]
    titan = stream(rt, "amazon.titan-text-express-v1", {"inputText": "hi"})
    assert titan[-1]["completionReason"] == "FINISH"
    assert "".join(c["outputText"] for c in titan).startswith("stub:")


# verifies(L2): aws/bedrockruntime:CountTokens
def test_count_tokens(url):
    rt = client(url)
    n = rt.count_tokens(modelId=HAIKU, input={"converse": {"messages": said("a b c d e f")}})["inputTokens"]
    assert n == rt.converse(modelId=HAIKU, messages=said("a b c d e f"))["usage"]["inputTokens"]
    assert rt.count_tokens(modelId=HAIKU, input={"invokeModel": {"body": json.dumps(ANTHROPIC)}})["inputTokens"] > 0


# verifies(L2): aws/bedrock:ListFoundationModels,GetFoundationModel
# verifies(L2): aws/bedrock:ListInferenceProfiles,GetInferenceProfile
def test_catalog(url):
    b = client(url, "bedrock")
    every = b.list_foundation_models()["modelSummaries"]
    assert HAIKU in {m["modelId"] for m in every}
    embeddings = b.list_foundation_models(byOutputModality="EMBEDDING")["modelSummaries"]
    assert embeddings and all(m["outputModalities"] == ["EMBEDDING"] for m in embeddings)
    assert {m["providerName"] for m in b.list_foundation_models(byProvider="anthropic")["modelSummaries"]} == {"Anthropic"}
    one = b.get_foundation_model(modelIdentifier=HAIKU)["modelDetails"]
    assert one["modelArn"] == f"arn:aws:bedrock:{REGION}::foundation-model/{HAIKU}"
    assert b.get_foundation_model(modelIdentifier=one["modelArn"])["modelDetails"] == one
    assert code(lambda: b.get_foundation_model(modelIdentifier="nope")) == "ResourceNotFoundException"

    profiles, token = [], {}
    while True:
        page = b.list_inference_profiles(maxResults=2, **token)
        profiles += page["inferenceProfileSummaries"]
        if "nextToken" not in page:
            break
        token = {"nextToken": page["nextToken"]}
    ids = {p["inferenceProfileId"] for p in profiles}
    assert f"us.{HAIKU}" in ids
    got = b.get_inference_profile(inferenceProfileIdentifier=f"us.{HAIKU}")
    assert got["models"][0]["modelArn"] == one["modelArn"]


@pytest.fixture(scope="module")
def enforced():
    yield from start({"MCLE_IAM": "enforce"})


def user(url, *statements):
    iam, name = client(url, "iam"), f"u{uuid.uuid4().hex[:12]}"
    iam.create_user(UserName=name)
    iam.put_user_policy(UserName=name, PolicyName="p", PolicyDocument=json.dumps(
        {"Version": "2012-10-17", "Statement": list(statements)}))
    key = iam.create_access_key(UserName=name)["AccessKey"]
    return {"aws_access_key_id": key["AccessKeyId"], "aws_secret_access_key": key["SecretAccessKey"]}


def test_iam_judges_the_model(enforced):
    fm = f"arn:aws:bedrock:{REGION}::foundation-model/"
    profile = f"arn:aws:bedrock:{REGION}:{ACCOUNT}:inference-profile/us.{HAIKU}"
    allow = {"Effect": "Allow", "Action": "bedrock:InvokeModel", "Resource": [fm + HAIKU, profile]}
    rt = client(enforced, **user(enforced, allow))
    for model in (HAIKU, f"us.{HAIKU}", fm + HAIKU):
        rt.converse(modelId=model, messages=said("x"))
        invoke(rt, model, ANTHROPIC)
    for sibling in (SONNET, f"us.{SONNET}"):
        assert code(lambda: rt.converse(modelId=sibling, messages=said("x"))) == "AccessDeniedException"
        assert code(lambda: invoke(rt, sibling, ANTHROPIC)) == "AccessDeniedException"
    # Streams need their own action.
    assert code(lambda: rt.converse_stream(modelId=HAIKU, messages=said("x"))) == "AccessDeniedException"
    assert code(lambda: stream(rt, HAIKU, ANTHROPIC)) == "AccessDeniedException"

    both = ["bedrock:InvokeModel", "bedrock:InvokeModelWithResponseStream"]
    rt = client(enforced, **user(enforced, {"Effect": "Allow", "Action": both, "Resource": "*"},
                                 {"Effect": "Deny", "Action": "bedrock:*", "Resource": fm + HAIKU}))
    list(rt.converse_stream(modelId=SONNET, messages=said("x"))["stream"])
    assert code(lambda: rt.converse(modelId=HAIKU, messages=said("x"))) == "AccessDeniedException"
    assert code(lambda: stream(rt, HAIKU, ANTHROPIC)) == "AccessDeniedException"
    with pytest.raises(ClientError) as e:
        rt.converse_stream(modelId=HAIKU, messages=said("x"))
    assert "explicit deny" in e.value.response["Error"]["Message"]


def arns(model=HAIKU):
    """Model and profile ARNs that name another region or account than the request's."""
    return [
        f"arn:aws:bedrock:us-west-2::foundation-model/{model}",
        f"arn:aws:bedrock:{REGION}:{ACCOUNT}:foundation-model/{model}",
        f"arn:aws:bedrock:us-west-2:{ACCOUNT}:inference-profile/us.{model}",
        f"arn:aws:bedrock:{REGION}:999999999999:inference-profile/us.{model}",
        f"arn:aws:bedrock:{REGION}::inference-profile/us.{model}",
        # A profile ID under the model kind, and a model ID under the profile kind.
        f"arn:aws:bedrock:{REGION}::foundation-model/us.{model}",
        f"arn:aws:bedrock:{REGION}:{ACCOUNT}:inference-profile/{model}",
    ]


@pytest.mark.parametrize("arn", arns())
def test_a_deny_is_not_avoided_by_another_arn(enforced, arn):
    fm = f"arn:aws:bedrock:{REGION}::foundation-model/{HAIKU}"
    profile = f"arn:aws:bedrock:{REGION}:{ACCOUNT}:inference-profile/us.{HAIKU}"
    allow = {"Effect": "Allow", "Action": "bedrock:*", "Resource": "*"}
    kind = arn.split(":")[5].split("/")[0]

    def lookup(control):
        if kind == "foundation-model":
            return lambda: control.get_foundation_model(modelIdentifier=arn)
        return lambda: control.get_inference_profile(inferenceProfileIdentifier=arn)

    # With nothing denied, the ARN itself is refused.
    creds = user(enforced, allow)
    rt = client(enforced, **creds)
    assert code(lambda: rt.converse(modelId=arn, messages=said("x"))) == "ValidationException"
    assert code(lambda: invoke(rt, arn, ANTHROPIC)) == "ValidationException"
    assert code(lookup(client(enforced, "bedrock", **creds))) == "ValidationException"

    creds = user(enforced, allow, {"Effect": "Deny", "Action": "bedrock:*", "Resource": [fm, profile]})
    rt = client(enforced, **creds)
    refused = {"ValidationException", "AccessDeniedException"}
    assert code(lambda: rt.converse(modelId=arn, messages=said("x"))) in refused
    assert code(lambda: invoke(rt, arn, ANTHROPIC)) in refused
    assert code(lookup(client(enforced, "bedrock", **creds))) in refused


def test_a_profile_also_needs_the_model_behind_it(enforced):
    fm = f"arn:aws:bedrock:{REGION}::foundation-model/{HAIKU}"
    profile = f"arn:aws:bedrock:{REGION}:{ACCOUNT}:inference-profile/us.{HAIKU}"
    actions = ["bedrock:InvokeModel", "bedrock:InvokeModelWithResponseStream", "bedrock:CountTokens"]

    def calls(rt, model):
        return [
            lambda: rt.converse(modelId=model, messages=said("x")),
            lambda: list(rt.converse_stream(modelId=model, messages=said("x"))["stream"]),
            lambda: invoke(rt, model, ANTHROPIC),
            lambda: stream(rt, model, ANTHROPIC),
            lambda: rt.count_tokens(modelId=model, input={"converse": {"messages": said("x")}}),
        ]

    allow_all = {"Effect": "Allow", "Action": actions, "Resource": "*"}
    for denied in ([allow_all, {"Effect": "Deny", "Action": "bedrock:*", "Resource": fm}],
                   [{"Effect": "Allow", "Action": actions, "Resource": profile}]):
        rt = client(enforced, **user(enforced, *denied))
        for model in (f"us.{HAIKU}", profile):
            for call in calls(rt, model):
                assert code(call) == "AccessDeniedException"
    rt = client(enforced, **user(enforced, {"Effect": "Allow", "Action": actions, "Resource": [profile, fm]}))
    for model in (f"us.{HAIKU}", profile, HAIKU, fm):
        for call in calls(rt, model):
            call()


def test_a_region_offers_only_its_own_profiles(url):
    for region, geo, other in ((REGION, "us", "eu"), ("eu-west-1", "eu", "us")):
        rt, control = (client(url, s, region) for s in ("bedrock-runtime", "bedrock"))
        for prefix in (geo, "global"):
            rt.converse(modelId=f"{prefix}.{HAIKU}", messages=said("x"))
            control.get_inference_profile(inferenceProfileIdentifier=f"{prefix}.{HAIKU}")
        assert code(lambda: rt.converse(modelId=f"{other}.{HAIKU}", messages=said("x"))) \
            == "ValidationException"
        assert code(lambda: control.get_inference_profile(
            inferenceProfileIdentifier=f"{other}.{HAIKU}")) == "ResourceNotFoundException"
