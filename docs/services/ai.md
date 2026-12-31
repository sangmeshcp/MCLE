# Model APIs

Not in 0.2.0: this is in [Unreleased](../../CHANGELOG.md#unreleased).

MCLE answers model API calls so that code which uses them can be tested with no account, no cost
and no network. **No model runs inside MCLE.** See [RFC 0014](../../rfcs/0014-ai-gateway.md) and
[decision 0056](../decisions/0056-ai-gateway.md).

## What answers

In this order:

1. A [scripted rule](#scripted-replies) that matches.
2. The local server named by `MCLE_AI_URL`, if set.
3. The stub.

The stub's reply depends on the request alone, so the same request gives the same bytes in every
run:

| Request | Reply |
|---|---|
| Text | `stub:` and 16 hexadecimal digits of the request's SHA-256, cut at the token limit and stop sequences |
| A named tool, or "any tool" | One tool call with the smallest arguments the schema allows |
| A response schema | The smallest document the schema allows |
| Embeddings | A unit vector derived from the model and input, of the model's size |

A stubbed reply is **not** a model's reply. Nothing about quality, wording, safety behaviour or
when a model decides to call a tool can be tested with it. Token counts are estimates from the
length of the text, not any vendor's tokenizer. The coverage report and `/_mcle/requests` show
these calls with the outcome `ok (stub)`.

## Scripted replies

```sh
curl "$AWS_ENDPOINT_URL/_mcle/ai/rules" -d '{"contains": "weather", "reply": "sunny", "times": 1}'
```

A rule takes `model` (a glob), `contains` (text in the last user message), one of `reply` or
`tool_call` (`{"name", "arguments"}`), `content_filter`, `error`
(`{"status", "code", "message", "after_chunks"}`) and `times`. The first match wins. Rules are
per sandbox, at most 1,000, and are kept in snapshots. `DELETE` clears them, and a
[seed file](../configuration.md#seeding-and-resetting) can hold them:

```yaml
ai:
  rules:
    - { model: "anthropic.*", reply: "hello" }
```

An `error` with `after_chunks` above 0 fails a stream part way through; with 0 the call is
refused. For throttling, server errors and latency (to test client timeouts) use the ordinary
[fault rules](../testing.md) on the operation.

`GET /_mcle/ai/calls` returns the last 200 requests of the sandbox, for assertions. They hold
your prompts; `MCLE_AI_CAPTURE=0` turns this off. `DELETE` clears them.

## A local server

```sh
MCLE_AI_URL=http://127.0.0.1:11434/v1 MCLE_AI_MODEL_MAP='*=llama3.2' mcle start
```

Chat and embedding calls of every cloud then go to that OpenAI-compatible server (Ollama, vLLM,
llama.cpp and the like).

| Variable | Meaning |
|---|---|
| `MCLE_AI_URL` | Base URL, plain `http://` |
| `MCLE_AI_MODEL_MAP` | `requested=local` pairs separated by commas; `*` stands for every other model |
| `MCLE_AI_API_KEY` | Sent to the server as a bearer token |
| `MCLE_AI_ALLOW_REMOTE` | `1` to allow a host that is not loopback, such as `host.docker.internal`. Prompts then cross the network unencrypted |
| `MCLE_AI_CAPTURE` | `0` to keep no copy of requests |

- MCLE refuses to start with a URL that is not loopback unless `MCLE_AI_ALLOW_REMOTE=1`, and
  checks the resolved address again when it connects.
- The caller's credentials and headers are never sent on. Redirects are not followed, an answer
  is limited to 4 MiB and 120 seconds, and no proxy variable is used.
- A server that is down or answers badly gives the caller the vendor's 5xx error. MCLE never
  falls back to the stub.
- Embeddings must have the size the vendor model has, or the one asked for.
- The server is asked for the whole reply, which MCLE then streams.

## Amazon Bedrock

`boto3` and the other SDKs work with `AWS_ENDPOINT_URL`.

- `bedrock-runtime`: `Converse`, `ConverseStream`, `InvokeModel`,
  `InvokeModelWithResponseStream` and `CountTokens`, with tool use and JSON schema output.
  `InvokeModel` takes the Anthropic, Titan text and embedding, Nova, Llama, Mistral 7B and
  Cohere embedding bodies.
- `bedrock`: `ListFoundationModels`, `GetFoundationModel`, `ListInferenceProfiles` and
  `GetInferenceProfile` over a fixed list of models.
- A model ID, a cross-region profile ID or either one's ARN is accepted. Anything else is a
  `ValidationException`, as is an ARN of another region, a foundation model ARN with an account
  or a profile ARN of another account.
- Under `--iam enforce`, `Converse` and `InvokeModel` need `bedrock:InvokeModel` and their
  streaming forms `bedrock:InvokeModelWithResponseStream`, on the foundation model
  (`arn:aws:bedrock:<region>::foundation-model/<id>`) or inference profile ARN. A call through a
  profile needs the action on both the profile and the foundation model behind it (in the
  request's region; AWS also checks the other regions the profile routes to). `CountTokens`
  does the same with `bedrock:CountTokens`.

## Azure OpenAI

Chat completions (with and without `stream=True`, tool calls, JSON and JSON schema response
formats) and embeddings, with the `openai` client's `AzureOpenAI`. `mcle env` sets
`AZURE_OPENAI_ENDPOINT` and a placeholder `AZURE_OPENAI_API_KEY`.

- With a host of `<account>.openai.azure.com` (send it as the `Host` header when the client
  points at `localhost`), the deployment must exist on that Cognitive Services account, made by
  Terraform or the management API, and its model answers. With any other host the deployment
  name is taken as the model.
- A model name that contains `embedding` serves embeddings only.
- Under `--iam enforce`, an Entra ID token needs
  `Microsoft.CognitiveServices/accounts/OpenAI/deployments/chat/completions/action` or
  `.../deployments/embeddings/action` on the account (the built-in role
  `Cognitive Services OpenAI User` has both). An `api-key` is not judged, as account keys do not
  pass through role assignments in Azure; MCLE accepts any key.

## Vertex AI

`generateContent`, `streamGenerateContent`, `countTokens` and, for text embeddings, `predict` on
Google publisher models, under `v1` and `v1beta1`. Any `gemini-*` model ID is accepted. With
`google-genai`:

```python
genai.Client(vertexai=True, project="demo", location="us-central1", credentials=credentials,
             http_options=types.HttpOptions(base_url="http://localhost:4700"))
```

Under `--iam enforce` each call needs `aiplatform.endpoints.predict` on
`projects/{project}/locations/{location}/publishers/google/models/{model}` (`roles/aiplatform.user`
has it); bindings with a `resource.name` condition and deny policies apply. Only the REST API is
served, not gRPC.

## OCI Generative AI

`Chat` (GENERIC and COHERE formats, with and without streaming) and `EmbedText`, on-demand
serving, with `oci.generative_ai_inference.GenerativeAiInferenceClient(config,
service_endpoint="http://localhost:4700")`. Cohere model IDs take the COHERE format, others
GENERIC. Under `--iam enforce`, compartment policies on `generative-ai-chat`,
`generative-ai-text-embedding` or `generative-ai-family` apply, with `use` or higher.

## IBM watsonx.ai

Chat and text generation (both with and without streaming), embeddings, the foundation model list
and the space and project lookups, tested with `ibm-watsonx-ai`. The client keeps its IBM Cloud
URL. It needs a proxy that sends IBM Cloud hosts to MCLE, which [`mcle tf`](../terraform.md)
provides to whatever program it is told to run:

```sh
mcle tf --terraform python3 -- app.py
```

```python
credentials = Credentials(url="https://us-south.ml.cloud.ibm.com", api_key=os.environ["IC_API_KEY"])
model = ModelInference(model_id="ibm/granite-3-8b-instruct", credentials=credentials, space_id="my-space")
model.chat(messages=[{"role": "user", "content": "hello"}])
```

`mcle tf` also sets the certificate variables, and keeps state in `.mcle/state.json`. Requests to
hosts that are not a cloud's still go to the internet. Scripted rules are at
`$MCLE_ENDPOINT/_mcle/ai/rules`.

The client caps `ibm-cos-sdk` below 2.15, so it cannot be installed beside a newer COS client.

Any space or project ID is accepted. Under `--iam enforce` the model calls need `pm-20.text.chat`,
`.generate` or `.embed` (the `Writer` role has them), and the lookup the client makes first needs
`pm-20.space.read` or `pm-20.project.read` (`Viewer` has them). A policy picks a project by
`serviceInstance`, or a space by `resourceType` `space` and `resource`. Context-based
restrictions on `pm-20` apply. The action names are MCLE's own.

## What is not emulated

Images, documents, audio and video; guardrails, knowledge bases, agents, batch and asynchronous
jobs; reasoning and caching settings. They are refused, not ignored. Streams are built in full
before the first byte is sent. See [known gaps](../known-gaps.md).

## Vertex AI Search

Data stores, engines and documents of the default collection, with inline document import.
They are records: nothing is indexed, and `search`, `answer`, recommendations and
conversations are refused.
