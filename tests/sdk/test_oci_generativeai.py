"""OCI Generative AI inference with the `oci` client."""
import json

import oci
import pytest
import requests
from oci.generative_ai_inference import models as G

from conftest import start
from test_oci_iam import TENANCY, signer
from test_oci_iam_compartments import Tenant, enforce

CHAT = "meta.llama-3.3-70b-instruct"


@pytest.fixture(scope="module")
def world(tmp_path_factory):
    for url in start():
        yield Tenant(url, tmp_path_factory.mktemp("keys"))


@pytest.fixture(autouse=True)
def clean(world):
    yield
    requests.delete(f"{world.url}/_mcle/ai/rules", timeout=10).raise_for_status()


def client(t, auth=None):
    cfg, sign = auth if auth else (t.cfg, t.admin)
    return oci.generative_ai_inference.GenerativeAiInferenceClient(
        cfg, signer=sign, service_endpoint=t.url, retry_strategy=oci.retry.NoneRetryStrategy(), timeout=10)


def details(chat, model=CHAT, compartment=TENANCY):
    return G.ChatDetails(compartment_id=compartment, serving_mode=G.OnDemandServingMode(model_id=model),
                         chat_request=chat)


def generic(text="hello", **kwargs):
    return G.GenericChatRequest(messages=[G.UserMessage(content=[G.TextContent(text=text)])], **kwargs)


def ask(c, request=None, **kwargs):
    return c.chat(details(request or generic(), **kwargs)).data.chat_response


# verifies(L2): oci/generativeai:Chat
def test_chat(world):
    c = client(world)
    first = ask(c)
    text = first.choices[0].message.content[0].text
    assert text.startswith("stub:") and first.choices[0].finish_reason == "stop"
    assert first.usage.total_tokens == first.usage.prompt_tokens + first.usage.completion_tokens > 0
    assert ask(c).choices[0].message.content[0].text == text
    assert ask(c, generic(max_tokens=1)).choices[0].finish_reason == "length"

    tool = G.FunctionDefinition(name="weather", parameters={
        "type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]})
    used = ask(c, generic(tools=[tool], tool_choice=G.ToolChoiceRequired()))
    call = used.choices[0].message.tool_calls[0]
    assert call.name == "weather" and json.loads(call.arguments) == {"city": ""}
    history = [G.UserMessage(content=[G.TextContent(text="w")]), used.choices[0].message,
               G.ToolMessage(tool_call_id=call.id, content=[G.TextContent(text="21")])]
    done = ask(c, G.GenericChatRequest(messages=history, tools=[tool]))
    assert done.choices[0].message.content[0].text.startswith("stub:")

    said = ask(c, G.CohereChatRequest(message="hello", preamble_override="p", chat_history=[
        G.CohereUserMessage(message="a"), G.CohereChatBotMessage(message="b")]), model="cohere.command-r-08-2024")
    assert said.text.startswith("stub:") and said.finish_reason == "COMPLETE"


def test_stream(world):
    c = client(world)
    whole = ask(c).choices[0].message.content[0].text
    events = [json.loads(e.data) for e in c.chat(details(generic(is_stream=True))).data.events()]
    assert "".join(e["message"]["content"][0]["text"] for e in events if "message" in e) == whole
    assert events[-1]["finishReason"] == "stop"
    cohere = G.CohereChatRequest(message="hello", is_stream=True)
    events = [json.loads(e.data) for e in c.chat(details(cohere, model="cohere.command-r-08-2024")).data.events()]
    assert events[-1]["finishReason"] == "COMPLETE" and events[0]["text"]


# verifies(L2): oci/generativeai:EmbedText
def test_embed(world):
    c = client(world)
    out = c.embed_text(G.EmbedTextDetails(
        compartment_id=TENANCY, serving_mode=G.OnDemandServingMode(model_id="cohere.embed-english-v3.0"),
        inputs=["a", "b"])).data
    assert [len(v) for v in out.embeddings] == [1024, 1024] and out.embeddings[0] != out.embeddings[1]


def test_errors(world):
    c = client(world)
    for request, model in [(generic(num_generations=2), CHAT), (generic(seed=1), CHAT), (generic(), "cohere.command-r"),
                           (generic(max_tokens=10**12), CHAT)]:
        with pytest.raises(oci.exceptions.ServiceError) as e:
            ask(c, request, model=model)
        assert e.value.status == 400
    with pytest.raises(oci.exceptions.ServiceError) as e:
        c.chat(G.ChatDetails(compartment_id=TENANCY, chat_request=generic(),
                             serving_mode=G.DedicatedServingMode(endpoint_id="ocid1.generativeaiendpoint.oc1..x")))
    assert e.value.status == 400
    deep = '{"compartmentId":' + "[" * 30000 + "]" * 30000 + "}"
    r = requests.post(f"{world.url}/20231130/actions/chat", data=deep, auth=world.admin, timeout=10)
    assert r.status_code == 400

    fault = {"service": "generativeai", "error": {"code": "TooManyRequests", "status": 429}, "times": 1}
    requests.post(f"{world.url}/_mcle/faults", json=fault, timeout=10).raise_for_status()
    with pytest.raises(oci.exceptions.ServiceError) as e:
        ask(c)
    assert e.value.status == 429


def test_compartment_policies(world):
    t = world
    app = t.compartment(TENANCY, "ai")
    other = t.compartment(TENANCY, "other")
    who = client(t, t.principal("modelers", "Allow group {group} to use generative-ai-chat in compartment ai"))
    denied = client(t, t.principal("barred", "Allow group {group} to use generative-ai-family in tenancy",
                                   "Deny group {group} to use generative-ai-chat in compartment ai"))
    enforce(t.url)
    try:
        assert ask(who, compartment=app).choices
        for c, compartment in [(who, other), (denied, app)]:
            with pytest.raises(oci.exceptions.ServiceError) as e:
                ask(c, compartment=compartment)
            assert e.value.status == 404
        assert ask(denied, compartment=other).choices
    finally:
        enforce(t.url, "audit")
