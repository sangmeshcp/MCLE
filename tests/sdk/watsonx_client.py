"""watsonx.ai through IBM's own client, `ibm-watsonx-ai`, on the ordinary IBM Cloud path.

The client caps `ibm-cos-sdk` below the version the main suite tests, so it has its own
requirements (requirements-watsonx.txt) and its own CI job, and this file is named so that
`pytest tests/sdk` does not collect it. Run it as `pytest tests/sdk/watsonx_client.py`.

The client is given real IBM Cloud URLs. `mcle tf` supplies the proxy that sends them to the
emulator; its own upstream proxy is a closed port, so no request can reach a real host."""
# verifies(L2): ibm/watsonx: text_chat, text_chat_stream, text_generation, text_generation_stream
# verifies(L2): ibm/watsonx: text_embeddings, list_foundation_model_specs, get_space, get_project
import json
import os
import subprocess
import sys
import tempfile
import time

import pytest
import requests
from ibm_watsonx_ai import APIClient, Credentials
from ibm_watsonx_ai.foundation_models import Embeddings, ModelInference
from ibm_watsonx_ai.wml_client_error import WMLClientError

from conftest import _binary

URL = "https://us-south.ml.cloud.ibm.com"
MODEL = "ibm/granite-3-8b-instruct"
EMBEDDER = "ibm/slate-30m-english-rtrvr-v2"
ACCOUNT = "6d636c65000000000000000000000000"
CLOSED = "http://127.0.0.1:1"
# Writes the environment `mcle tf` gave it, then lives until its input closes.
CHILD = "import json,os,sys; json.dump(dict(os.environ), open(sys.argv[1], 'w')); sys.stdin.read()"
ADMIN = "admin-key"


@pytest.fixture(scope="module")
def emulator():
    """Yields the environment in which a client's IBM Cloud URLs reach the emulator."""
    with tempfile.TemporaryDirectory() as d:
        seen = os.path.join(d, "env.json")
        closed = {k: CLOSED for k in ("HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy")}
        proc = subprocess.Popen(
            [_binary(), "tf", "--port", "0", "--seed", "7", "--ca-dir", os.path.join(d, "ca"),
             "--state", os.path.join(d, "state.json"), "--terraform", sys.executable, "--",
             "-c", CHILD, seen],
            stdin=subprocess.PIPE, env={**os.environ, **closed, "NO_PROXY": "", "no_proxy": ""})
        try:
            deadline = time.time() + 30
            while True:
                try:
                    with open(seen) as f:
                        env = json.load(f)
                    break
                except (OSError, ValueError):
                    assert time.time() < deadline and proc.poll() is None, "mcle tf did not start"
                    time.sleep(0.02)
            yield env
        finally:
            proc.stdin.close()
            proc.wait(timeout=30)


@pytest.fixture(autouse=True)
def proxied(emulator, monkeypatch, tmp_path):
    for name in ("HTTPS_PROXY", "https_proxy", "NO_PROXY", "no_proxy", "SSL_CERT_FILE", "REQUESTS_CA_BUNDLE"):
        if name in emulator:
            monkeypatch.setenv(name, emulator[name])
    for name in ("HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"):
        monkeypatch.setenv(name, CLOSED)
    monkeypatch.setenv("HOME", str(tmp_path))
    yield
    admin(emulator, "DELETE", "/_mcle/ai/rules")
    admin(emulator, "DELETE", "/_mcle/faults")
    admin(emulator, "POST", "/_mcle/iam/mode", json={"mode": "audit"})


def admin(env, method, path, **kw):
    """A request to the emulator's own address, for setup the client has no call for."""
    r = requests.request(method, env["MCLE_ENDPOINT"] + path, timeout=30, **kw)
    assert r.status_code < 300, r.text
    return r


def rule(env, **body):
    admin(env, "POST", "/_mcle/ai/rules", json=body)


def client(key=ADMIN, **scope):
    return APIClient(Credentials(url=URL, api_key=key), **scope)


def model(key=ADMIN, project_id=None, space_id=None, **kw):
    if project_id is None and space_id is None:
        space_id = "space-1"
    return ModelInference(model_id=MODEL, credentials=Credentials(url=URL, api_key=key),
                          project_id=project_id, space_id=space_id, **kw)


def ask(m, text="hello", **kw):
    return m.chat(messages=[{"role": "user", "content": text}], **kw)


def said(response):
    return response["choices"][0]["message"]["content"]


def streamed(m, text="hello", **kw):
    return list(m.chat_stream(messages=[{"role": "user", "content": text}], **kw))


def text_of(chunks):
    return "".join(c["choices"][0]["delta"].get("content", "") for c in chunks if c["choices"])


WEATHER = [{"type": "function", "function": {"name": "weather", "parameters": {
    "type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}}}]


def test_a_real_host_that_is_not_ibm_cloud_cannot_be_reached(emulator):
    with pytest.raises(requests.exceptions.ConnectionError):
        requests.get("https://example.com/", timeout=10)


def test_the_client_writes_nothing_under_its_home(emulator, tmp_path):
    assert said(ask(model()))
    assert list(tmp_path.iterdir()) == []


def test_model_list(emulator):
    specs = client().foundation_models
    ids = lambda listed: {m["model_id"] for m in listed["resources"]}
    chat, embed = ids(specs.get_chat_model_specs()), ids(specs.get_embeddings_model_specs())
    assert MODEL in chat and EMBEDDER in embed and not chat & embed
    assert ids(specs.get_model_specs()) == chat | embed
    assert specs.get_model_specs(model_id=MODEL)["model_id"] == MODEL
    assert model().get_details()["model_id"] == MODEL


def test_chat(emulator):
    m = model()
    first = ask(m)
    assert said(first).startswith("stub:") and first["choices"][0]["finish_reason"] == "stop"
    assert first["model_id"] == MODEL and first["usage"]["total_tokens"] > 0
    assert said(ask(m)) == said(first) and said(ask(m, "other")) != said(first)
    short = ask(m, params={"max_tokens": 1})
    assert short["choices"][0]["finish_reason"] == "length" and len(said(short)) < len(said(first))

    chunks = streamed(m)
    assert len(chunks) > 2 and text_of(chunks) == said(first)
    assert chunks[-1]["choices"][0]["finish_reason"] == "stop"


def test_tools(emulator):
    m = model()
    used = ask(m, tools=WEATHER, tool_choice_option="required")
    assert used["choices"][0]["finish_reason"] == "tool_calls"
    call = used["choices"][0]["message"]["tool_calls"][0]
    assert call["function"]["name"] == "weather"
    assert json.loads(call["function"]["arguments"]) == {"city": ""}

    rule(emulator, contains="Oslo", tool_call={"name": "weather", "arguments": {"city": "Oslo"}}, times=1)
    call = ask(m, "weather in Oslo?", tools=WEATHER)["choices"][0]["message"]["tool_calls"][0]
    assert json.loads(call["function"]["arguments"]) == {"city": "Oslo"}
    rule(emulator, contains="Oslo", tool_call={"name": "weather", "arguments": {"city": "Oslo"}}, times=1)
    chunks = streamed(m, "weather in Oslo?", tools=WEATHER)
    calls = [c for chunk in chunks for c in chunk["choices"][0]["delta"].get("tool_calls", [])]
    assert calls[0]["function"]["name"] == "weather"
    assert json.loads("".join(c["function"]["arguments"] for c in calls)) == {"city": "Oslo"}

    after = m.chat(messages=[
        {"role": "user", "content": "weather in Oslo?"},
        {"role": "assistant", "tool_calls": [call]},
        {"role": "tool", "tool_call_id": call["id"], "content": "rain"}], tools=WEATHER)
    assert said(after)


def test_generation(emulator):
    m = model()
    text = m.generate_text(prompt="hello")
    assert text.startswith("stub:") and m.generate_text(prompt="hello") == text
    result = m.generate(prompt="hello")["results"][0]
    assert result["generated_text"] == text and result["stop_reason"] == "eos_token"
    assert result["generated_token_count"] > 0 and result["input_token_count"] > 0
    assert "".join(m.generate_text_stream(prompt="hello")) == text
    cut = m.generate(prompt="hello", params={"max_new_tokens": 1})["results"][0]
    assert cut["stop_reason"] == "max_tokens" and text.startswith(cut["generated_text"]) and cut["generated_text"] != text
    assert m.generate_text(prompt=["a", "b"]) == [m.generate_text(prompt="a"), m.generate_text(prompt="b")]

    rule(emulator, contains="capital", reply="Paris. END not this", times=2)
    stops = {"stop_sequences": ["END"]}
    assert m.generate_text(prompt="the capital?", params=stops) == "Paris. "
    assert "".join(m.generate_text_stream(prompt="the capital?", params=stops)) == "Paris. "


def test_scripted_rules_answer_in_order(emulator):
    rule(emulator, model="ibm/granite-*", contains="colour", reply="blue", times=1)
    m = model()
    assert said(ask(m, "which colour?")) == "blue"
    assert said(ask(m, "which colour?")).startswith("stub:")


def test_embeddings(emulator):
    credentials = Credentials(url=URL, api_key=ADMIN)
    e = Embeddings(model_id=EMBEDDER, credentials=credentials, project_id="project-1")
    vectors = e.embed_documents(texts=["a", "b"])
    assert [len(v) for v in vectors] == [384, 384] and vectors[0] != vectors[1]
    assert e.embed_query(text="a") == vectors[0]
    out = e.generate(inputs=["a", "bb"], params={"return_options": {"input_text": True}})
    assert [r["input"]["text"] for r in out["results"]] == ["a", "bb"] and out["input_token_count"] > 0
    large = Embeddings(model_id="intfloat/multilingual-e5-large", credentials=credentials, space_id="space-1")
    assert len(large.embed_query(text="a")) == 1024


def test_spaces_and_projects(emulator):
    in_space = client(space_id="space-1")
    assert in_space.default_space_id == "space-1" and in_space.default_project_id is None
    assert said(ask(ModelInference(model_id=MODEL, api_client=in_space)))
    in_project = client(project_id="project-1")
    assert in_project.default_project_id == "project-1"
    assert said(ask(ModelInference(model_id=MODEL, api_client=in_project)))
    assert in_project.set.default_space("space-2") == "SUCCESS" and in_project.default_project_id is None


def test_errors(emulator):
    with pytest.raises(WMLClientError, match="ibm/unknown"):
        ModelInference(model_id="ibm/unknown", credentials=Credentials(url=URL, api_key=ADMIN), space_id="s")
    m = model()
    with pytest.raises(WMLClientError) as refused:
        ask(m, params={"n": 2})
    assert "invalid_request_entity" in str(refused.value) and "n must be 1" in str(refused.value)
    rule(emulator, contains="bad", content_filter=True)
    assert ask(m, "bad")["choices"][0]["finish_reason"] == "content_filter"


def test_throttling_is_retried_by_the_client(emulator):
    m = model(max_retries=2, delay_time=0.01)
    limited = {"status": 429, "code": "rate_limit_reached_requests", "message": "slow down"}
    rule(emulator, contains="busy", error=limited, times=2)
    rule(emulator, contains="busy", reply="done")
    assert said(ask(m, "busy")) == "done"

    rule(emulator, contains="stuck", error=limited, times=3)
    with pytest.raises(WMLClientError, match="rate_limit_reached_requests"):
        ask(m, "stuck")

    fault = {"service": "watsonx", "error": {"code": "service_unavailable", "status": 503}, "times": 1}
    admin(emulator, "POST", "/_mcle/faults", json=fault)
    assert said(ask(m)).startswith("stub:")


def test_a_stream_can_fail_part_way(emulator):
    rule(emulator, contains="drop", reply="one two three four five six seven eight",
         error={"status": 500, "code": "internal_error", "message": "the model stopped", "after_chunks": 1})
    with pytest.raises(WMLClientError, match="the model stopped"):
        streamed(model(), "drop")


def token(env, key):
    return admin(env, "POST", "/identity/token", data={
        "grant_type": "urn:ibm:params:oauth:grant-type:apikey", "apikey": key}).json()["access_token"]


class Restricted:
    """A service ID that holds only the access the test gives it."""

    def __init__(self, env, name):
        self.env = env
        self.headers = {"authorization": f"Bearer {token(env, ADMIN)}"}
        sid = admin(env, "POST", "/v1/serviceids/", headers=self.headers,
                    json={"account_id": ACCOUNT, "name": name}).json()
        self.iam_id = sid["iam_id"]
        self.key = admin(env, "POST", "/v1/apikeys", headers=self.headers,
                         json={"name": name, "iam_id": self.iam_id, "account_id": ACCOUNT}).json()["apikey"]

    def allow(self, role, **attributes):
        attributes = {"accountId": ACCOUNT, "serviceName": "pm-20", **attributes}
        admin(self.env, "POST", "/v1/policies", headers={**self.headers, "Host": "iam.cloud.ibm.com"}, json={
            "type": "access", "subjects": [{"attributes": [{"name": "iam_id", "value": self.iam_id}]}],
            "roles": [{"role_id": f"crn:v1:bluemix:public:iam::::{role}"}],
            "resources": [{"attributes": [{"name": k, "value": v} for k, v in attributes.items()]}]})


def enforce(env, on=True):
    admin(env, "POST", "/_mcle/iam/mode", json={"mode": "enforce" if on else "audit"})


def forbidden(call):
    with pytest.raises(WMLClientError) as err:
        call()
    assert "forbidden" in str(err.value), str(err.value)


def test_access_policies_and_restrictions(emulator):
    writer, viewer = Restricted(emulator, "writer"), Restricted(emulator, "viewer")
    writer.allow("serviceRole:Writer", serviceInstance="project-1")
    writer.allow("serviceRole:Writer", resourceType="space", resource="space-1")
    viewer.allow("role:Viewer", serviceInstance="project-1")
    enforce(emulator)

    assert said(ask(model(writer.key, project_id="project-1")))
    assert said(ask(model(writer.key, space_id="space-1")))
    # The client looks the space or project up first, so this is `get_project` being refused.
    forbidden(lambda: client(writer.key, project_id="project-2"))
    forbidden(lambda: client(writer.key, space_id="space-2"))

    def unchecked(key, project):
        c = APIClient(Credentials(url=URL, api_key=key))
        c.default_project_id = project
        return ModelInference(model_id=MODEL, api_client=c, validate=False)

    for op in (lambda m: ask(m), lambda m: streamed(m), lambda m: m.generate_text(prompt="x"),
               lambda m: list(m.generate_text_stream(prompt="x"))):
        forbidden(lambda: op(unchecked(writer.key, "project-2")))
        # A viewer may look the project up and run no model.
        forbidden(lambda: op(model(viewer.key, project_id="project-1")))
    forbidden(lambda: Embeddings(model_id=EMBEDDER, credentials=Credentials(url=URL, api_key=viewer.key),
                                 project_id="project-1").embed_query(text="x"))

    # A context-based restriction is IBM Cloud's explicit deny: it beats the access policy.
    allowed = model(writer.key, project_id="project-1")
    enforce(emulator, False)
    owner = Restricted(emulator, "owner")
    zone = admin(emulator, "POST", "/v1/zones", headers=owner.headers, json={
        "name": "office", "account_id": ACCOUNT,
        "addresses": [{"type": "ipAddress", "value": "203.0.113.10"}]}).json()
    restriction = admin(emulator, "POST", "/v1/rules", headers=owner.headers, json={
        "description": "models from the office", "enforcement_mode": "enabled",
        "contexts": [{"attributes": [{"name": "networkZoneId", "value": zone["id"]}]}],
        "resources": [{"attributes": [{"name": "accountId", "value": ACCOUNT},
                                      {"name": "serviceName", "value": "pm-20"}]}]}).json()
    enforce(emulator)
    try:
        forbidden(lambda: ask(allowed))
    finally:
        enforce(emulator, False)
        admin(emulator, "DELETE", f"/v1/rules/{restriction['id']}", headers=owner.headers)
