"""Vertex AI publisher models with the `google-genai` client."""
import json

import pytest
import requests
from google import genai
from google.api_core.client_options import ClientOptions
from google.auth.credentials import Credentials
from google.cloud import iam_v2, resourcemanager_v3
from google.genai import errors, types
from google.iam.v1 import policy_pb2
from google.type import expr_pb2

from conftest import start

P = "aiproj"
MODEL = "gemini-2.5-flash"
WEATHER = types.Tool(function_declarations=[types.FunctionDeclaration(name="weather", parameters=types.Schema(
    type="OBJECT", properties={"city": types.Schema(type="STRING")}, required=["city"]))])


class Static(Credentials):
    def __init__(self, token="t"):
        super().__init__()
        self.token = token

    def refresh(self, request):
        pass


@pytest.fixture(scope="module")
def url():
    yield from start()


@pytest.fixture(autouse=True)
def clean(url):
    yield
    requests.delete(f"{url}/_mcle/ai/rules", timeout=10).raise_for_status()


def client(url, token="t"):
    return genai.Client(vertexai=True, project=P, location="us-central1", credentials=Static(token),
                        http_options=types.HttpOptions(base_url=url, timeout=10000))


def ask(c, text="hello", model=MODEL, **config):
    return c.models.generate_content(model=model, contents=text,
                                     config=types.GenerateContentConfig(**config) if config else None)


# verifies(L2): gcp/aiplatform:projects.locations.publishers.models.generateContent
def test_generate(url):
    c = client(url)
    first = ask(c)
    assert first.text.startswith("stub:") and first.candidates[0].finish_reason == types.FinishReason.STOP
    u = first.usage_metadata
    assert u.total_token_count == u.prompt_token_count + u.candidates_token_count > 0
    assert ask(c).text == first.text and ask(c, "other").text != first.text
    assert ask(c, max_output_tokens=1).candidates[0].finish_reason == types.FinishReason.MAX_TOKENS

    used = ask(c, tools=[WEATHER], tool_config=types.ToolConfig(
        function_calling_config=types.FunctionCallingConfig(mode="ANY")))
    call = used.function_calls[0]
    assert call.name == "weather" and call.args == {"city": ""}
    done = c.models.generate_content(model=MODEL, contents=[
        types.Content(role="user", parts=[types.Part(text="w")]), used.candidates[0].content,
        types.Content(role="user", parts=[types.Part.from_function_response(name="weather", response={"c": 1})])],
        config=types.GenerateContentConfig(tools=[WEATHER], system_instruction="s"))
    assert done.text.startswith("stub:")

    shaped = ask(c, response_mime_type="application/json", response_schema=types.Schema(
        type="OBJECT", properties={"n": types.Schema(type="INTEGER")}, required=["n"]))
    assert json.loads(shaped.text) == {"n": 0}


# verifies(L2): gcp/aiplatform:projects.locations.publishers.models.streamGenerateContent
def test_stream(url):
    c = client(url)
    whole = ask(c)
    chunks = list(c.models.generate_content_stream(model=MODEL, contents="hello"))
    assert len(chunks) > 1 and "".join(ch.text or "" for ch in chunks) == whole.text
    assert chunks[-1].candidates[0].finish_reason == types.FinishReason.STOP
    assert chunks[-1].usage_metadata == whole.usage_metadata

    requests.post(f"{url}/_mcle/ai/rules", timeout=10, json={
        "contains": "fail", "reply": "a reply that is long enough to be cut",
        "error": {"status": 500, "after_chunks": 1}}).raise_for_status()
    # Recent clients raise on the error message that ends the stream; older ones pass over it.
    try:
        got = list(c.models.generate_content_stream(model=MODEL, contents="fail"))
    except errors.APIError:
        pass
    else:
        assert not any(ch.candidates and ch.candidates[0].finish_reason for ch in got)

    path = f"{url}/v1/projects/{P}/locations/us-central1/publishers/google/models/{MODEL}:streamGenerateContent"
    failed = requests.post(path + "?alt=sse", json={"contents": [{"parts": [{"text": "fail"}]}]}, timeout=10)
    assert json.loads(failed.text.strip().splitlines()[-1][6:])["error"]["code"] == 500
    plain = requests.post(path, json={"contents": [{"parts": [{"text": "hello"}]}]}, timeout=10).json()
    assert "".join(p.get("text", "") for m in plain for p in m["candidates"][0]["content"]["parts"]) == whole.text


# verifies(L2): gcp/aiplatform:projects.locations.publishers.models.predict
# verifies(L2): gcp/aiplatform:projects.locations.publishers.models.countTokens
def test_embeddings_and_tokens(url):
    c = client(url)
    out = c.models.embed_content(model="text-embedding-005", contents=["a", "b"],
                                 config=types.EmbedContentConfig(output_dimensionality=128))
    assert [len(e.values) for e in out.embeddings] == [128, 128]
    assert out.embeddings[0].values != out.embeddings[1].values
    assert c.models.count_tokens(model=MODEL, contents="hello there").total_tokens > 0


def test_errors(url):
    c = client(url)
    for config in [{"candidate_count": 2}, {"presence_penalty": 1.0},
                   {"safety_settings": [types.SafetySetting(category="HARM_CATEGORY_HARASSMENT",
                                                            threshold="BLOCK_NONE")]},
                   {"max_output_tokens": 10_000_000}, {"response_mime_type": "text/x.enum"}]:
        with pytest.raises(errors.ClientError) as e:
            ask(c, **config)
        assert e.value.code == 400
    with pytest.raises(errors.ClientError) as e:
        ask(c, model="claude-3")
    assert e.value.code == 404
    path = f"{url}/v1/projects/{P}/locations/us-central1/publishers/google/models/{MODEL}:generateContent"
    deep = '{"contents":' + "[" * 30000 + "]" * 30000 + "}"
    r = requests.post(path, data=deep, headers={"content-type": "application/json"}, timeout=10)
    assert r.status_code == 400

    fault = {"service": "aiplatform", "error": {"code": "RESOURCE_EXHAUSTED", "status": 429}, "times": 1}
    requests.post(f"{url}/_mcle/faults", json=fault, timeout=10).raise_for_status()
    with pytest.raises(errors.ClientError) as e:
        ask(c)
    assert e.value.code == 429


def opts(url):
    return dict(transport="rest", credentials=Static(), client_options=ClientOptions(api_endpoint=url))


def token(url, email):
    import base64
    body = {"iss": email, "scope": "https://www.googleapis.com/auth/cloud-platform", "aud": f"{url}/token"}
    assertion = "e30." + base64.urlsafe_b64encode(json.dumps(body).encode()).rstrip(b"=").decode() + ".sig"
    return requests.post(f"{url}/token", timeout=10, data={
        "grant_type": "urn:ietf:params:oauth:grant-type:jwt-bearer", "assertion": assertion}).json()["access_token"]


def test_iam_judges_the_model(url):
    email = f"caller@{P}.iam.gserviceaccount.com"
    base = f"projects/{P}/locations/us-central1/publishers/google/models"
    crm = resourcemanager_v3.ProjectsClient(**opts(url))
    policy = crm.get_iam_policy(request={"resource": f"projects/{P}", "options": {"requested_policy_version": 3}})
    policy.version = 3
    del policy.bindings[:]
    policy.bindings.append(policy_pb2.Binding(
        role="roles/aiplatform.user", members=[f"serviceAccount:{email}"],
        condition=expr_pb2.Expr(title="one model", expression=f"resource.name == '{base}/{MODEL}'")))
    crm.set_iam_policy(request={"resource": f"projects/{P}", "policy": policy})
    caller = client(url, token(url, email))

    requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"}, timeout=10)
    try:
        assert ask(caller).text
        with pytest.raises(errors.ClientError) as e:
            ask(caller, model="gemini-2.5-pro")
        assert e.value.code == 403
        with pytest.raises(errors.ClientError) as e:
            ask(client(url, token(url, f"nobody@{P}.iam.gserviceaccount.com")))
        assert e.value.code == 403
    finally:
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": "audit"}, timeout=10)

    # A deny policy beats the role.
    attach = f"cloudresourcemanager.googleapis.com%2Fprojects%2F{P}"
    rule = iam_v2.DenyRule(
        denied_principals=[f"principal://iam.googleapis.com/projects/-/serviceAccounts/{email}"],
        denied_permissions=["aiplatform.googleapis.com/endpoints.predict"])
    iam_v2.PoliciesClient(**opts(url)).create_policy(request={
        "parent": f"policies/{attach}/denypolicies", "policy_id": "no-models",
        "policy": {"rules": [{"deny_rule": rule}]}}).result()
    requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"}, timeout=10)
    try:
        with pytest.raises(errors.ClientError) as e:
            ask(caller)
        assert e.value.code == 403
    finally:
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": "audit"}, timeout=10)
