"""watsonx.ai inference over HTTP, in the shapes of the IBM Cloud API reference."""
import base64
import json

import pytest
import requests
from ibm_cloud_sdk_core.authenticators import NoAuthAuthenticator
from ibm_platform_services.context_based_restrictions_v1 import ContextBasedRestrictionsV1

from conftest import start

MODEL = "ibm/granite-3-8b-instruct"
EMBEDDER = "ibm/slate-30m-english-rtrvr-v2"
ACCOUNT = "6d636c65000000000000000000000000"


@pytest.fixture(scope="module")
def url():
    yield from start()


@pytest.fixture(autouse=True)
def clean(url):
    yield
    requests.delete(f"{url}/_mcle/ai/rules", timeout=10).raise_for_status()


def token(iam_id="IBMid-test"):
    part = lambda v: base64.urlsafe_b64encode(json.dumps(v).encode()).decode().rstrip("=")
    claims = {"iam_id": iam_id, "iat": 1, "exp": 4102444800, "account": {"bss": ACCOUNT}}
    return f"{part({'alg': 'none'})}.{part(claims)}.x"


def post(url, op, body, iam_id="IBMid-test"):
    return requests.post(f"{url}/ml/v1/text/{op}?version=2024-05-01", timeout=10, json=body,
                         headers={"authorization": f"Bearer {token(iam_id)}"})


def chat(url, text="hello", iam_id="IBMid-test", project="p1", **extra):
    return post(url, "chat", {"model_id": MODEL, "project_id": project,
                              "messages": [{"role": "user", "content": text}], **extra}, iam_id)


def events(response):
    assert response.headers["content-type"].startswith("text/event-stream")
    return [json.loads(line[6:]) for line in response.text.splitlines() if line.startswith("data: ")]


# verifies(L1): ibm/watsonx:text_chat,text_chat_stream
def test_chat(url):
    first = chat(url).json()
    choice = first["choices"][0]
    assert choice["message"]["content"].startswith("stub:") and choice["finish_reason"] == "stop"
    assert first["usage"]["total_tokens"] > 0 and chat(url).json()["choices"][0] == choice
    assert chat(url, max_tokens=1).json()["choices"][0]["finish_reason"] == "length"

    tools = [{"type": "function", "function": {"name": "weather", "parameters": {
        "type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}}}]
    used = chat(url, tools=tools, tool_choice_option="required").json()
    call = used["choices"][0]["message"]["tool_calls"][0]
    assert json.loads(call["function"]["arguments"]) == {"city": ""}

    chunks = events(post(url, "chat_stream", {"model_id": MODEL, "project_id": "p1",
                                              "messages": [{"role": "user", "content": "hello"}]}))
    text = "".join(c["choices"][0]["delta"].get("content", "") for c in chunks)
    assert text == choice["message"]["content"] and chunks[-1]["choices"][0]["finish_reason"] == "stop"


# verifies(L1): ibm/watsonx:text_generation,text_generation_stream
def test_generation(url):
    body = {"model_id": MODEL, "project_id": "p1", "input": "hello"}
    out = post(url, "generation", body).json()["results"][0]
    assert out["generated_text"].startswith("stub:") and out["stop_reason"] == "eos_token"
    chunks = events(post(url, "generation_stream", body))
    assert "".join(c["results"][0]["generated_text"] for c in chunks) == out["generated_text"]
    cut = post(url, "generation", {**body, "parameters": {"max_new_tokens": 1}}).json()
    assert cut["results"][0]["stop_reason"] == "max_tokens"


# verifies(L1): ibm/watsonx:text_embeddings,list_foundation_model_specs,get_space
def test_embeddings_models_and_spaces(url):
    out = post(url, "embeddings", {"model_id": EMBEDDER, "space_id": "s", "inputs": ["a", "b"]}).json()
    vectors = [r["embedding"] for r in out["results"]]
    assert [len(v) for v in vectors] == [384, 384] and vectors[0] != vectors[1]
    listed = requests.get(f"{url}/ml/v1/foundation_model_specs?version=2024-05-01", timeout=10,
                          headers={"Host": "us-south.ml.cloud.ibm.com"}).json()
    assert EMBEDDER in [m["model_id"] for m in listed["resources"]]
    space = requests.get(f"{url}/v2/spaces/s1", timeout=10, headers={"authorization": f"Bearer {token()}"})
    assert space.json()["metadata"]["id"] == "s1"


def test_errors(url):
    for extra in [{"n": 2}, {"logprobs": True}, {"max_tokens": 10**12}]:
        r = chat(url, **extra)
        assert r.status_code == 400 and r.json()["errors"][0]["code"] == "invalid_request_entity"
    r = post(url, "chat", {"model_id": "ibm/unknown", "project_id": "p", "messages": []})
    assert r.status_code == 404 and r.json()["errors"][0]["code"] == "model_not_supported"
    deep = '{"model_id":' + "[" * 30000 + "]" * 30000 + "}"
    r = requests.post(f"{url}/ml/v1/text/chat?version=2024-05-01", data=deep, timeout=10,
                      headers={"authorization": f"Bearer {token()}", "content-type": "application/json"})
    assert r.status_code == 400
    fault = {"service": "watsonx", "error": {"code": "rate_limit_reached_requests", "status": 429}, "times": 1}
    requests.post(f"{url}/_mcle/faults", json=fault, timeout=10).raise_for_status()
    assert chat(url).status_code == 429


def policy(url, iam_id, attributes):
    attributes = {"accountId": ACCOUNT, "serviceName": "pm-20", **attributes}
    requests.post(f"{url}/v1/policies", timeout=10, headers={"Host": "iam.cloud.ibm.com",
                  "authorization": f"Bearer {token()}"}, json={
        "type": "access", "subjects": [{"attributes": [{"name": "iam_id", "value": iam_id}]}],
        "roles": [{"role_id": "crn:v1:bluemix:public:iam::::serviceRole:Writer"}],
        "resources": [{"attributes": [{"name": k, "value": v} for k, v in attributes.items()]}],
    }).raise_for_status()


def test_access_policies_and_restrictions(url):
    policy(url, "IBMid-space", {"resourceType": "space", "resource": "s1"})
    policy(url, "IBMid-project", {"serviceInstance": "p1"})

    def in_space(space):
        return post(url, "chat", {"model_id": MODEL, "space_id": space,
                                  "messages": [{"role": "user", "content": "x"}]}, "IBMid-space").status_code

    requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"}, timeout=10)
    try:
        assert in_space("s1") == 200 and in_space("s2") == 403
        assert chat(url, iam_id="IBMid-project").status_code == 200
        assert chat(url, iam_id="IBMid-project", project="p2").status_code == 403
        assert chat(url, iam_id="IBMid-nobody").status_code == 403
    finally:
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": "audit"}, timeout=10)

    # A context-based restriction is IBM Cloud's explicit deny: it beats the access policy.
    cbr = ContextBasedRestrictionsV1(authenticator=NoAuthAuthenticator())
    cbr.set_service_url(url)
    cbr.set_default_headers({"Authorization": f"Bearer {token()}"})
    zone = cbr.create_zone(name="office", account_id=ACCOUNT,
                           addresses=[{"type": "ipAddress", "value": "203.0.113.10"}]).get_result()
    cbr.create_rule(description="models from the office", enforcement_mode="enabled",
                    contexts=[{"attributes": [{"name": "networkZoneId", "value": zone["id"]}]}],
                    resources=[{"attributes": [{"name": "accountId", "value": ACCOUNT},
                                               {"name": "serviceName", "value": "pm-20"}]}])
    requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"}, timeout=10)
    try:
        assert chat(url, iam_id="IBMid-project").status_code == 403
    finally:
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": "audit"}, timeout=10)
