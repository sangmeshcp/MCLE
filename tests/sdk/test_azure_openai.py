"""Azure OpenAI with the `openai` client against the stub and scripted rules."""
import json
import uuid

import openai
import pytest
import requests
from azure.core.credentials import AccessToken
from azure.mgmt.authorization import AuthorizationManagementClient
from azure.mgmt.cognitiveservices import CognitiveServicesManagementClient

from conftest import start

SUB = "00000000-0000-0000-0000-000000000000"
TENANT = "00000000-0000-0000-0000-000000000001"
CHAT = "Microsoft.CognitiveServices/accounts/OpenAI/deployments/chat/completions/action"
TOOLS = [{"type": "function", "function": {"name": "weather", "parameters": {
    "type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}}}]


@pytest.fixture(scope="module")
def url():
    yield from start()


@pytest.fixture(autouse=True)
def clean(url):
    yield
    requests.delete(f"{url}/_mcle/ai/rules", timeout=10).raise_for_status()


def client(url, **kwargs):
    kwargs.setdefault("api_key", "k")
    return openai.AzureOpenAI(azure_endpoint=url, api_version="2024-10-21", max_retries=0, timeout=10, **kwargs)


def rule(url, **body):
    requests.post(f"{url}/_mcle/ai/rules", json=body, timeout=10).raise_for_status()


def ask(c, text="hello", deployment="gpt-4o", **kwargs):
    return c.chat.completions.create(model=deployment, messages=[{"role": "user", "content": text}], **kwargs)


# verifies(L2): azure/openai:ChatCompletions_Create
def test_chat(url):
    c = client(url)
    first = ask(c)
    text = first.choices[0].message.content
    assert text.startswith("stub:") and first.choices[0].finish_reason == "stop"
    assert first.usage.total_tokens == first.usage.prompt_tokens + first.usage.completion_tokens > 0
    assert ask(c).choices[0].message.content == text
    assert ask(c, deployment="other").choices[0].message.content != text
    assert ask(c, max_completion_tokens=1).choices[0].finish_reason == "length"

    used = ask(c, tools=TOOLS, tool_choice="required")
    call = used.choices[0].message.tool_calls[0]
    assert used.choices[0].finish_reason == "tool_calls" and json.loads(call.function.arguments) == {"city": ""}
    done = c.chat.completions.create(model="gpt-4o", tools=TOOLS, messages=[
        {"role": "system", "content": "s"}, {"role": "user", "content": [{"type": "text", "text": "w"}]},
        used.choices[0].message.model_dump(exclude_none=True),
        {"role": "tool", "tool_call_id": call.id, "content": "21"}])
    assert done.choices[0].finish_reason == "stop"

    shaped = ask(c, response_format={"type": "json_schema", "json_schema": {"name": "n", "schema": {
        "type": "object", "properties": {"n": {"type": "integer"}}, "required": ["n"]}}})
    assert json.loads(shaped.choices[0].message.content) == {"n": 0}
    assert json.loads(ask(c, response_format={"type": "json_object"}).choices[0].message.content) == {}


def test_chat_stream(url):
    c = client(url)
    whole = ask(c)
    chunks = list(ask(c, stream=True, stream_options={"include_usage": True}))
    text = "".join(ch.choices[0].delta.content or "" for ch in chunks if ch.choices)
    assert text == whole.choices[0].message.content
    assert chunks[-2].choices[0].finish_reason == "stop" and chunks[-1].usage == whole.usage

    chunks = list(ask(c, stream=True, tools=TOOLS, tool_choice={"type": "function", "function": {"name": "weather"}}))
    calls = [d for ch in chunks for d in (ch.choices[0].delta.tool_calls or [])]
    assert calls[0].function.name == "weather"
    assert json.loads("".join(d.function.arguments or "" for d in calls)) == {"city": ""}

    rule(url, contains="fail", reply="a reply that is long enough to be cut", error={"status": 500, "after_chunks": 1})
    seen = []
    with pytest.raises(openai.APIError):
        for ch in ask(c, "fail", stream=True):
            seen.append(ch)
    assert len(seen) == 2


def test_errors_and_rules(url):
    c = client(url)
    for kwargs in [{"n": 2}, {"logprobs": True}, {"functions": [{"name": "f"}]}, {"modalities": ["audio"]},
                   {"max_tokens": 10**12}, {"presence_penalty": 1}]:
        with pytest.raises(openai.BadRequestError):
            ask(c, **kwargs)
    with pytest.raises(openai.BadRequestError):
        c.chat.completions.create(model="gpt-4o", messages=[{"role": "user", "content": [
            {"type": "image_url", "image_url": {"url": "http://example.invalid/x.png"}}]}])
    deep = '{"messages":' + "[" * 30000 + "]" * 30000 + "}"
    r = requests.post(f"{url}/openai/deployments/g/chat/completions", data=deep, timeout=10,
                      headers={"api-key": "k", "content-type": "application/json"})
    assert r.status_code == 400

    rule(url, contains="filtered", error={"status": 400, "code": "content_filter", "message": "filtered"}, times=1)
    with pytest.raises(openai.BadRequestError) as e:
        ask(c, "filtered")
    assert e.value.code == "content_filter"
    rule(url, content_filter=True, times=1)
    assert ask(c).choices[0].finish_reason == "content_filter"

    fault = {"service": "openai", "error": {"code": "429", "status": 429}, "times": 1}
    requests.post(f"{url}/_mcle/faults", json=fault, timeout=10).raise_for_status()
    with pytest.raises(openai.RateLimitError):
        ask(c)


# verifies(L2): azure/openai:embeddings_create
def test_embeddings(url):
    c = client(url)
    one = c.embeddings.create(model="text-embedding-3-small", input="hello")
    assert len(one.data[0].embedding) == 1536 and one.usage.prompt_tokens > 0
    two = c.embeddings.create(model="text-embedding-3-large", input=["a", "b"], dimensions=256)
    assert [len(d.embedding) for d in two.data] == [256, 256] and two.data[0].embedding != two.data[1].embedding
    plain = c.embeddings.create(model="text-embedding-3-small", input="hello", encoding_format="float")
    assert plain.data[0].embedding == pytest.approx(one.data[0].embedding)
    for kwargs in [{"input": ["x"] * 5000}, {"input": [[1, 2]]}, {"input": "x", "dimensions": 100000},
                   {"input": ["x"] * 2000}]:
        with pytest.raises(openai.BadRequestError):
            c.embeddings.create(model="text-embedding-3-large", **kwargs)


class Token:
    def get_token(self, *scopes, **kwargs):
        return AccessToken("mcle-test-token", 4102444800)


def management(url, client_type):
    return client_type(Token(), SUB, base_url=url, connection_verify=False)


def account(url, https, deployment="chat", model="gpt-4o"):
    name = f"aoai{uuid.uuid4().hex[:10]}"
    cs = management(https, CognitiveServicesManagementClient)
    cs.accounts.begin_create("rg", name, {"location": "eastus", "kind": "OpenAI", "sku": {"name": "S0"},
                                          "properties": {"customSubDomainName": name}}).result()
    cs.deployments.begin_create_or_update("rg", name, deployment, {
        "properties": {"model": {"format": "OpenAI", "name": model, "version": "1"}},
        "sku": {"name": "Standard", "capacity": 1}}).result()
    return name


def test_deployments_of_an_account(url):
    https = url.replace("http://", "https://")
    requests.put(f"{url}/subscriptions/{SUB}/resourcegroups/rg?api-version=2021-04-01",
                 json={"location": "eastus"}, timeout=10).raise_for_status()
    name = account(url, https)
    host = {"Host": f"{name}.openai.azure.com"}
    c = client(url, default_headers=host)
    assert ask(c, deployment="chat").model == "gpt-4o"
    with pytest.raises(openai.NotFoundError) as e:
        ask(c, deployment="missing")
    assert e.value.code == "DeploymentNotFound"


@pytest.fixture(scope="module")
def enforced():
    yield from start({"MCLE_IAM": "enforce"})


def token(oid):
    import base64
    part = lambda v: base64.urlsafe_b64encode(json.dumps(v).encode()).decode().rstrip("=")
    return f"{part({'alg': 'none'})}.{part({'oid': oid, 'tid': TENANT})}."


OPENAI_USER = "5e0bd9bd-7b93-4f28-af87-19fc36ad61bd"
OWNER = "8e3af657-a8ff-443c-a75c-2fe8c4bcb635"


def assign(url, scope, principal, admin, role=OPENAI_USER):
    requests.put(
        f"{url}{scope}/providers/Microsoft.Authorization/roleAssignments/{uuid.uuid4()}?api-version=2022-04-01",
        headers={"authorization": f"Bearer {token(admin)}"}, timeout=10,
        json={"properties": {"principalId": principal, "roleDefinitionId":
              f"/subscriptions/{SUB}/providers/Microsoft.Authorization/roleDefinitions/{role}"}}).raise_for_status()


def test_rbac_judges_the_account(enforced):
    url = enforced
    admin = str(uuid.uuid4())
    head = {"authorization": f"Bearer {token(admin)}"}
    # The first assignment turns evaluation on, so whoever sets up gets Owner first.
    assign(url, f"/subscriptions/{SUB}", admin, admin, OWNER)
    requests.put(f"{url}/subscriptions/{SUB}/resourcegroups/rg?api-version=2021-04-01",
                 headers=head, json={"location": "eastus"}, timeout=10).raise_for_status()
    base = f"{url}/subscriptions/{SUB}/resourceGroups/rg/providers/Microsoft.CognitiveServices/accounts"
    names = [f"aoai{uuid.uuid4().hex[:10]}" for _ in range(2)]
    for name in names:
        requests.put(f"{base}/{name}?api-version=2025-06-01", headers=head, timeout=10,
                     json={"location": "eastus", "kind": "OpenAI", "sku": {"name": "S0"}}).raise_for_status()
        requests.put(f"{base}/{name}/deployments/chat?api-version=2025-06-01", headers=head, timeout=10,
                     json={"properties": {"model": {"name": "gpt-4o"}}}).raise_for_status()
    user = str(uuid.uuid4())
    scope = f"/subscriptions/{SUB}/resourceGroups/rg/providers/Microsoft.CognitiveServices/accounts/{names[0]}"
    assign(url, scope, user, admin)

    def caller(name):
        return client(url, api_key=None, azure_ad_token=token(user),
                      default_headers={"Host": f"{name}.openai.azure.com"})

    assert ask(caller(names[0]), deployment="chat").choices
    with pytest.raises(openai.PermissionDeniedError):
        ask(caller(names[1]), deployment="chat")
    with pytest.raises(openai.PermissionDeniedError):
        ask(client(url, api_key=None, azure_ad_token=token(str(uuid.uuid4())),
                   default_headers={"Host": f"{names[0]}.openai.azure.com"}), deployment="chat")

    # A deny assignment beats the role.
    requests.put(
        f"{url}{scope}/providers/Microsoft.Authorization/denyAssignments/{uuid.uuid4()}?api-version=2022-04-01",
        headers=head, timeout=10,
        json={"properties": {"denyAssignmentName": "no", "scope": scope,
                             "permissions": [{"dataActions": [CHAT]}],
                             "principals": [{"id": user}]}}).raise_for_status()
    with pytest.raises(openai.PermissionDeniedError):
        ask(caller(names[0]), deployment="chat")
