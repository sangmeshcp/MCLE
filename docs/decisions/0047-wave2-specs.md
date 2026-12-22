# 0047 — Specs to vendor for Wave 2

Date: 2026-12-22 · Status: proposed

## Decision

Nothing is vendored by this record. It lists what W2.2 to W2.5, W2.7, W2.9 and W2.10 would
need, so the owner can approve once. Each batch vendors its own files and records them in
`specs/specs.lock` (decision 0003).

## Sources and licences

| Source repository | Licence | Already in `specs/specs.lock` |
|---|---|---|
| `aws/api-models-aws` | Apache-2.0 | yes |
| `Azure/azure-rest-api-specs` | MIT | yes |
| `googleapis/google-api-go-client` | BSD-3-Clause | yes |
| Oracle and IBM API documentation | proprietary, not redistributable | yes, as MCLE-authored excerpts |

On 2026-12-22 the first three `LICENSE` files were read from the `main` branch and every exact
path below answered `200` there. No file was downloaded into the repository. The licence of the
two excerpt sources is as recorded in `specs.lock`, not re-read.

Paths are relative to the repository. "In lock" means that exact file is vendored today.

## AWS (`aws/api-models-aws`, `models/...`, Apache-2.0)

`<id>/service/<v>/<id>-<v>.json`:

| Item | `<id>` | `<v>` | In lock |
|---|---|---|---|
| W2.2 | `ses` | `2010-12-01` | no |
| W2.2 | `sesv2` | `2019-09-27` | no |
| W2.2 | `sns` | `2010-03-31` | yes |
| W2.3 | `api-gateway` | `2015-07-09` | no |
| W2.3 | `apigatewayv2` | `2018-11-29` | no |
| W2.3 | `apigatewaymanagementapi` | `2018-11-29` | no |
| W2.4 | `sfn` | `2016-11-23` | no |
| W2.5 | `scheduler` | `2021-06-30` | no |
| W2.5 | `pipes` | `2015-10-07` | no |
| W2.5 | `eventbridge` (API destinations) | `2015-10-07` | yes |
| W2.5 | `firehose` | `2015-08-04` | no |
| W2.5 | `kafka` (MSK) | `2018-11-14` | no |
| W2.5 | `resource-groups-tagging-api` | `2017-01-26` | no |
| W2.7 | `cloudformation` | `2010-05-15` | no |
| W2.9 | `bedrock` | `2023-04-20` | no |
| W2.9 | `bedrock-runtime` | `2023-09-30` | no |
| W2.10 | `opensearch` | `2021-01-01` | no |
| W2.10 | `memorydb` | `2021-01-01` | no |

`pinpoint-sms-voice-v2/2022-03-31` (path checked) is only needed if SMS outside SNS is wanted.

## Azure (`Azure/azure-rest-api-specs`, `specification/...`, MIT)

The API version is a proposal; each batch confirms what the current SDK and `azurerm` send
`[VERIFY]`.

| Item | Path | In lock |
|---|---|---|
| W2.2 | `communication/resource-manager/Microsoft.Communication/Communication/stable/2025-05-01/CommunicationServices.json` | no |
| W2.2 | `communication/resource-manager/Microsoft.Communication/Communication/stable/2025-05-01/EmailServices.json` | no |
| W2.2 | `communication/data-plane/Email/stable/2025-09-01/CommunicationServicesEmail.json` | no |
| W2.7 | `resources/resource-manager/Microsoft.Resources/deployments/stable/2025-04-01/deployments.json` | no |
| W2.9 | `ai/data-plane/OpenAI.v1/azure-v1-v1-generated.json` | no |
| W2.9 | `cognitiveservices/resource-manager/Microsoft.CognitiveServices/CognitiveServices/stable/2025-06-01/cognitiveservices.json` | yes |
| W2.10 | `mysql/resource-manager/Microsoft.DBforMySQL/FlexibleServers/stable/2024-12-30/openapi.json` | no |

`resources/.../resources/stable/2021-04-01/resources.json` is vendored but has no deployment
operations. The dated `api-version` Azure OpenAI inference files were not found at the paths
tried; whether clients need them in addition to the v1 file is `[VERIFY]`.

## Google (`googleapis/google-api-go-client`, BSD-3-Clause)

`<api>/<v>/<api>-api.json`:

| Item | `<api>/<v>` | In lock |
|---|---|---|
| W2.3 | `apigateway/v1` | no |
| W2.4 | `workflows/v1` | no |
| W2.4 | `workflowexecutions/v1` | no |
| W2.5 | `eventarc/v1` | no |
| W2.5 | `managedkafka/v1` (if the MSK-style control plane covers GCP) | no |
| W2.9 | `aiplatform/v1` | no |
| W2.10 | `spanner/v1` | no |
| W2.10 | `bigtableadmin/v2` | no |
| W2.10 | `bigquery/v2` | yes |

There is no `bigtable/v2` discovery file (`404`); the data plane is gRPC only and depends on
W2.1.

## OCI and IBM (MCLE-authored excerpts, nothing vendored)

| Item | New excerpt | Checked against |
|---|---|---|
| W2.2 | OCI Email Delivery (control and submission) | docs.oracle.com API reference `[VERIFY]` |
| W2.9 | OCI Generative AI and inference | docs.oracle.com API reference `[VERIFY]` |
| W2.9 | IBM watsonx.ai | cloud.ibm.com/apidocs `[VERIFY]` |

## W2.10 runtime images (not specs)

Each needs its own check before use `[VERIFY all]`: OpenSearch (Apache-2.0), Valkey for
MemoryDB (BSD-3-Clause), MySQL Community (GPL-2.0; pulled and run, not redistributed), the
Google Spanner and Bigtable emulators (Cloud SDK terms). Google publishes no BigQuery emulator;
a third-party one needs a separate decision.
