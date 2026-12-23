# RFC 0014: AI gateway (W2.9)

- Status: accepted and implemented (the recommended answer to each open question; see docs/decisions/0056, which
  also lists where the implementation differs)
- Author: Sangamesh patil
- Affects: new `engines/aigateway`; new `services/aws/{bedrock,bedrockruntime}`,
  `services/azure/openai`, `services/gcp/aiplatform`, `services/oci/generativeai`,
  `services/ibm/watsonx`; `clouds/azure` host detection; `mcle-cli` (settings). DESIGN §1.3,
  §12.3.

## Motivation

Applications call model APIs; tests of them should not need accounts, money or network. DESIGN
§1.3 rules out hosting models: AI APIs proxy to a local OpenAI-compatible server or return a
deterministic stub.

## Design

### Engine

```rust
pub enum Role { System, User, Assistant, Tool }
pub enum Part {
    Text(String),
    ToolCall { id: String, name: String, arguments: Value },
    ToolResult { id: String, content: Value, is_error: bool },
}
pub struct Turn { pub role: Role, pub parts: Vec<Part> }
pub struct ToolDef { pub name: String, pub description: String, pub schema: Value }
pub enum ToolChoice { Auto, None, Any, Named(String) }

pub struct ChatRequest {
    pub model: String,
    pub turns: Vec<Turn>,
    pub tools: Vec<ToolDef>,
    pub tool_choice: ToolChoice,
    pub max_tokens: Option<u32>,
    pub stop: Vec<String>,
    pub temperature: Option<f32>,
    pub response_schema: Option<Value>,
}
pub enum StopReason { End, MaxTokens, StopSequence, ToolUse }
pub struct Usage { pub input: u32, pub output: u32 }

pub enum ChatEvent {
    Start,
    Text(String),
    ToolCall { id: String, name: String, arguments: String }, // argument chunks
    Stop { reason: StopReason, usage: Usage },
    Error(CloudError),
}

pub struct ChatResponse { pub parts: Vec<Part>, pub stop: StopReason, pub usage: Usage }

#[async_trait::async_trait]
pub trait Backend: Send + Sync {
    async fn chat(&self, sb: &SandboxId, r: &ChatRequest) -> Result<Vec<ChatEvent>, AiError>;
    async fn embed(&self, sb: &SandboxId, model: &str, input: &[String], dims: usize)
        -> Result<Vec<Vec<f32>>, AiError>;
}
pub struct StubBackend { /* host, rules */ }
pub struct OpenAiCompatible { /* base URL, model map */ }

impl AiEngine {
    pub fn new(host: &Host) -> Result<Self, AiError>;   // reads MCLE_AI_URL once
    pub async fn chat(&self, sb: &SandboxId, r: ChatRequest) -> Result<Vec<ChatEvent>, AiError>;
    pub fn collect(events: Vec<ChatEvent>) -> Result<ChatResponse, AiError>;
}
```

The engine knows no vendor model IDs or wire formats. Facades translate: Bedrock `Converse`,
`ConverseStream`, `InvokeModel[WithResponseStream]` (per model family body) and token counting;
Azure OpenAI chat completions and embeddings; Vertex `generateContent`,
`streamGenerateContent` and `predict`; OCI `Chat`/`EmbedText`; watsonx chat, generation and
embeddings. Model catalogs (`ListFoundationModels` and the like) are static lists per facade.
An unknown model ID fails with the vendor's error. An unsupported feature (image or document
parts, guardrails, knowledge bases, agents, batch jobs) is rejected, not dropped.

### Stub

The reply is a function of the canonical request only, so it does not depend on call order:

- Text: `stub:<first 16 hex of SHA-256(request)>`, cut at `max_tokens` and stop sequences.
- `ToolChoice::Named` or `Any`: one tool call with the smallest arguments valid for the schema.
  `Auto`: text.
- `response_schema`: a minimal valid document.
- Embeddings: a unit vector seeded from the input, of the model's documented size.
- Usage: a whitespace and length estimate, documented as approximate.

Scripted replies override it, through `POST /_mcle/ai/rules` or the seed file:
`{model?, contains?, reply | tool_call | error, times?}`, first match wins, per sandbox.

### Local server backend

`MCLE_AI_URL=http://127.0.0.1:11434/v1` sends chat and embeddings to an OpenAI-compatible
server. `MCLE_AI_MODEL_MAP` maps requested IDs to local names; `MCLE_AI_API_KEY` is optional.
A backend that is down or answers badly produces a vendor 5xx error. It never falls back to
the stub.

### Streaming

`mcle_sdk::io::Body` has no streaming variant. The first version renders the whole event list
into one `Body::Bytes` (AWS event stream framing for Bedrock, SSE for OpenAI and Vertex, per
facade). SDK iterators work; timing is not incremental. A `Body::Stream` variant is an SDK
change and is left to a later RFC.

### Pipeline, faults, clock, IDs

Every model call is an ordinary declared operation (`bedrock:InvokeModel` on the model ARN, and
the equivalents), so IAM, coverage, fault rules and sandboxes apply without new code. Faults
cover throttling, 5xx and latency; a scripted `error` rule placed after N chunks gives a
mid-stream failure. Response and tool call IDs come from the request hash; timestamps from
`Host::clock`. The engine makes no calls to other MCLE services, so it needs no `Invoker`; tool
calls are executed by the client, as with the real APIs.

### Persistence

Namespaces `ai-rules` and `ai-calls` (last 200 requests per sandbox, for assertions at
`GET /_mcle/ai/calls`). Both are in snapshots. The backend URL is not.

### Security

- Default is the stub: no network at all.
- `MCLE_AI_URL` must be loopback (`127.0.0.0/8`, `::1`, `localhost`); any other host also needs
  `MCLE_AI_ALLOW_REMOTE=1`, and a startup warning names it. Plain HTTP only; redirects are not
  followed; client credentials and cloud headers are never forwarded. Only the CLI environment
  sets these, never an API call, rule or snapshot.
- Limits: request 4 MiB, response 4 MiB, 1,000 rules per sandbox, backend timeout 120 s.
- `ai-calls` holds prompts. It is bounded, sandbox scoped, cleared by reset, and can be turned
  off with `MCLE_AI_CAPTURE=0`. The request log of RFC 0007 records no bodies.
- A backend that points back at MCLE would recurse: requests carry `x-mcle-ai-hop` and a second
  hop is refused.

## Testing

No Docker or egress. SDK tests with boto3 `bedrock-runtime`, `openai` (`AzureOpenAI`)
`[VERIFY test requirement]`, `google-genai` or `google-cloud-aiplatform` over REST `[VERIFY]`,
`oci` and `ibm-watsonx-ai` `[VERIFY size and pins]`. The proxy backend is tested against a
small Python server started by the test on `127.0.0.1:0`. IAM allow and deny under `enforce`.
Terraform: the `aws_bedrock_foundation_models` data source, `azurerm_cognitive_deployment` (L1 through
`cognitiveservices`; the data plane reads those deployments).

## Alternatives

- **Bundle a small model:** large binary, non-deterministic, outside §1.3.
- **Facades proxy without a neutral engine:** five translations per feature, and no shared stub.
- **Record and replay real responses:** W3.3; can add a third `Backend` later.

## Migration

1. Engine, stub, rules. *Accept:* same request, same bytes, across restarts.
2. Bedrock runtime (Converse, then InvokeModel, then streams). *Accept:* boto3 text, tool use
   and stream tests; a throttling fault raises `ThrottlingException`.
3. Azure OpenAI data plane. *Accept:* `openai` client, with and without `stream=True`.
4. `OpenAiCompatible` backend. *Accept:* loopback test server; remote URL refused at start.
5. Vertex, then OCI and watsonx, one PR each. *Accept:* one SDK test per operation.

## Open questions

1. **What fidelity level is a stubbed answer?** *Recommend* L2 for the API behavior, with the
   report outcome `ok (stub)` `[core change]` so nobody reads it as model behavior.
2. **HTTPS backends** need a TLS client not in DESIGN §20. *Recommend* no for now.
3. **Is loopback enough inside containers** (`host.docker.internal`)? *Recommend* requiring
   `MCLE_AI_ALLOW_REMOTE=1` there; a fixed allowlist of names is easy to get wrong.
4. **True streaming.** *Recommend* deciding after users ask; it also affects other services.
