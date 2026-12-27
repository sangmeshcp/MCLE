# 0056: AI gateway

## Context

RFC 0014 left four open questions, and its implementation took choices the RFC does not spell out.

## Decisions

- A stubbed answer is L2 for the API behaviour. The facade marks it with the `x-mcle-stub`
  response header, and the gateway records the outcome as `ok (stub)`. No SDK type changed.
- The gateway serves `/_mcle/ai/*` by calling the engine. It holds no vendor knowledge.
- Streams are built in full and then sent; true streaming needs a `Body` change.
- Scripted rules apply with or without a local server backend, so failures can be injected in
  both. Rules gained `content_filter` to end a reply as a content filter would.
- The AWS event stream encoding is in `clouds/aws` (CRC-32 written out: no new dependency).
- The model catalog is fixed. Its IDs and the control-plane field values are from the AWS
  documentation as remembered [VERIFY].
- `AiEngine::new` returns the engine, not a `Result`: a facade constructor cannot fail. Bad
  `MCLE_AI_*` settings stop `mcle start`, and in an embedded host every model call fails.
- The local server is asked for a whole reply, never a stream. A `dimensions` member is sent
  with embedding requests, and an answer of another size is an error.
- Azure `api-key` requests are not judged: account keys do not pass through role assignments.
  Any key is accepted, and `disableLocalAuth` is not enforced.
- The Vertex spec is a subset of Google's discovery document (the publisher model methods), to
  keep hundreds of unrelated operations out of the coverage report. The OCI and watsonx specs
  are MCLE-authored excerpts.
- watsonx.ai stays L1. `ibm-watsonx-ai` (1.9.2 and earlier) requires `ibm-cos-sdk<2.15`, and the
  SDK suite pins and tests 2.15, so the client is not in the suite. It was run by hand: chat,
  generation, embeddings and the model list work with `Credentials(instance_id="openshift",
  version="5.1")` and a deployment space. [0073](0073-ibm-clients.md) replaces this: the client
  now runs in a CI job of its own.
- IBM action names (`pm-20.text.*`) and the Azure and OCI permission names are [VERIFY].
- The Terraform checks RFC 0014 lists were not run.
- A call through a Bedrock inference profile declares a second permission (RFC 0018) on
  `foundation-model-of/{modelId}`, which the AWS evaluator reads as the model behind the
  profile. For any other ID it is the same resource as the first check.
- `/_mcle/ai/*` is served by the gateway, which depends on the engine. RFC 0014 does not say who
  serves it. The only way a plugin reaches `/_mcle` is the `Inspector` trait, whose views are
  fixed (messages, invocations, mailbox); serving rules and captured calls through it would
  change `mcle-sdk` and needs an RFC.
