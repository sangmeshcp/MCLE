"""`MCLE_AI_URL`: model calls go to a local OpenAI-compatible server, here a test double."""
import json
import os
import subprocess
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import boto3
import openai
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

from conftest import _binary, start

HAIKU = "anthropic.claude-3-haiku-20240307-v1:0"


class Server(BaseHTTPRequestHandler):
    seen = []

    def log_message(self, *args):
        pass

    def reply(self, status, body, **headers):
        data = json.dumps(body).encode()
        self.send_response(status)
        for k, v in headers.items():
            self.send_header(k, v)
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["content-length"])))
        Server.seen.append((self.path, {k.lower(): v for k, v in self.headers.items()}, body))
        said = body["messages"][-1]["content"] if "messages" in body else ""
        if said == "break":
            return self.reply(500, {"error": "boom"})
        if said == "elsewhere":
            return self.reply(307, {}, location="/v1/second")
        if self.path.endswith("/embeddings"):
            return self.reply(200, {"data": [{"embedding": [0.5] * body["dimensions"]} for _ in body["input"]]})
        if said == "use":
            message = {"role": "assistant", "content": None, "tool_calls": [
                {"id": "c1", "type": "function", "function": {"name": "weather", "arguments": '{"city":"Oslo"}'}}]}
            return self.reply(200, {"choices": [{"message": message, "finish_reason": "tool_calls"}]})
        self.reply(200, {"choices": [{"message": {"role": "assistant", "content": "from the model"},
                                      "finish_reason": "stop"}],
                         "usage": {"prompt_tokens": 5, "completion_tokens": 3}})


@pytest.fixture(scope="module")
def backend():
    server = ThreadingHTTPServer(("127.0.0.1", 0), Server)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    yield f"http://127.0.0.1:{server.server_port}/v1"
    server.shutdown()


@pytest.fixture(scope="module")
def url(backend):
    yield from start({"MCLE_AI_URL": backend, "MCLE_AI_API_KEY": "local-key",
                      "MCLE_AI_MODEL_MAP": f"{HAIKU}=llama3,*=other"})


def bedrock(url):
    return boto3.client("bedrock-runtime", endpoint_url=url, region_name="us-east-1", aws_access_key_id="test",
                        aws_secret_access_key="test", config=Config(retries={"max_attempts": 1}, read_timeout=10))


def said(text):
    return [{"role": "user", "content": [{"text": text}]}]


def test_bedrock_uses_the_server(url):
    rt = bedrock(url)
    out = rt.converse(modelId=HAIKU, messages=said("hello"), inferenceConfig={"maxTokens": 9})
    assert out["output"]["message"]["content"] == [{"text": "from the model"}]
    assert out["usage"]["inputTokens"] == 5
    path, headers, body = Server.seen[-1]
    assert path == "/v1/chat/completions" and body["model"] == "llama3" and body["max_tokens"] == 9
    # Nothing of the caller's request but the prompt reaches the server.
    assert headers["authorization"] == "Bearer local-key" and headers["x-mcle-ai-hop"] == "1"
    assert not any(h.startswith(("x-amz", "x-ms", "api-key", "cookie")) for h in headers)
    assert "AWS4" not in json.dumps(headers) and "test" not in headers["authorization"]

    events = rt.converse_stream(modelId=HAIKU, messages=said("hello"))["stream"]
    assert "".join(e["contentBlockDelta"]["delta"]["text"] for e in events if "contentBlockDelta" in e) == "from the model"
    used = rt.converse(modelId=HAIKU, messages=said("use"), toolConfig={"tools": [
        {"toolSpec": {"name": "weather", "inputSchema": {"json": {"type": "object"}}}}]})
    assert used["stopReason"] == "tool_use"
    assert used["output"]["message"]["content"][0]["toolUse"]["input"] == {"city": "Oslo"}
    v = json.loads(rt.invoke_model(modelId="amazon.titan-embed-text-v2:0",
                                   body=json.dumps({"inputText": "x", "dimensions": 256}))["body"].read())
    assert v["embedding"] == [0.5] * 256 and Server.seen[-1][2]["model"] == "other"


def test_azure_uses_the_server(url):
    c = openai.AzureOpenAI(azure_endpoint=url, api_key="caller-key", api_version="2024-10-21", max_retries=0)
    out = c.chat.completions.create(model="gpt-4o", messages=[{"role": "user", "content": "hello"}])
    assert out.choices[0].message.content == "from the model"
    assert "caller-key" not in json.dumps(Server.seen[-1][1])


def test_a_failing_server_is_a_vendor_error(url):
    rt = bedrock(url)
    for text in ["break", "elsewhere"]:
        with pytest.raises(ClientError) as e:
            rt.converse(modelId=HAIKU, messages=said(text))
        assert e.value.response["Error"]["Code"] == "ServiceUnavailableException"
    # The redirect was not followed.
    assert not any(path == "/v1/second" for path, _, _ in Server.seen)


@pytest.mark.parametrize("bad", ["http://example.invalid/v1", "http://10.1.2.3:11434/v1", "https://127.0.0.1/v1"])
def test_start_refuses_an_unsafe_url(bad):
    done = subprocess.run([_binary(), "start", "--port", "0"], env={**os.environ, "MCLE_AI_URL": bad},
                          capture_output=True, text=True, timeout=20)
    assert done.returncode != 0 and "MCLE_AI_URL" in done.stderr
