# Seed files

A seed file lists the resources MCLE creates before your tests start: storage, secrets, queues,
topics, identities, permissions and functions, on all five clouds. In 0.2.0 it covers AWS storage,
secrets, parameters, queues and topics only, and ignores unknown keys.

```sh
mcle start --seed-file mcle.seed.yaml
```

```yaml
aws:
  buckets:
    - name: assets
      objects:
        - {key: docs/greeting.txt, file: greeting.txt}
  functions:
    - {name: hello, runtime: python3.12, handler: app.handler, code: ./hello}
gcp:
  topics:
    - {name: events, subscriptions: [audit]}
```

[examples/seed](https://github.com/sangmeshcp/MCLE/tree/main/examples/seed) uses every section.
CI reads what it creates back with each cloud's SDK and calls its functions.

- Each resource is created through the cloud's own API, so it is the same as one your code makes.
- A file is checked before anything is created: unknown keys, missing files and invalid YAML stop
  the start. YAML anchors, aliases and tags are not supported. A `.json` file works too.
- Creating something that exists already fails where the cloud's API does.
- Seeding is not held to `--iam enforce`, so a file can grant permissions and go on creating
  resources. `requests` are the exception: they are judged as the caller their headers name.
- Other ways to apply one: files in [`--init-dir`](migrating-from-localstack.md#init-hooks), and
  [`POST /_mcle/seed`](configuration.md#seeding-and-resetting) for one sandbox at any time.

## Shared rules

| Key | Value |
|---|---|
| `objects` | A list of `key` with `body` (text) or `file` (a path). |
| `secrets` | A list of `name` and `value`. |
| `code` | A directory, which is zipped, or a zip file. Up to 250 MB. |
| `environment` | Variables of a function. |

Paths start at the seed file's directory. A document sent to `/_mcle/seed` cannot name local
files. Where an entry of a named list needs only a name, write the name alone: `buckets: [uploads]`.

## AWS

`region` defaults to `us-east-1`.

| Key | Entries |
|---|---|
| `buckets` | `name`, `objects` |
| `secrets` | `name`, `value` |
| `parameters` | `name`, `value`, `type` (default `String`) |
| `queues`, `topics` | `name` |
| `policies` | `name`, `document` |
| `roles` | `name`; `service` that may assume it (default `lambda.amazonaws.com`) or a `trust` document; `policies` (names from above, or ARNs); `policy`, an inline document |
| `users` | `name`, `policies`, `policy` |
| `functions` | `name`, `runtime`, `handler`, `code`, `role` (a name or ARN), `environment`, `timeout`, `memory` |

A function without `role` gets the ARN of a role `mcle-seed`, which does not exist: its calls are
made with the caller's key.

## Azure

Everything goes into `resource_group` (default `mcle-seed`), which is created. `location` defaults
to `eastus`.

| Key | Entries |
|---|---|
| `resource_groups` | Names of further groups |
| `storage_accounts` | `name`, `containers` (`name`, `objects`), `queues`, `tables` |
| `key_vaults` | `name`, `secrets` |
| `service_buses` | `name`, `queues`, `topics` (`name`, `subscriptions`) |
| `identities` | Names of user-assigned managed identities |
| `role_assignments` | `role` (its display name), `identity` or `principal_id`, `scope` (default the resource group) |
| `functions` | `name` of the function app, `runtime` (`python` or `node`), `code`, `environment` |

## Google Cloud

`project` defaults to the one `mcle env` prints, `region` to `us-central1`.

| Key | Entries |
|---|---|
| `buckets` | `name`, `objects` |
| `secrets` | `name`, `value` |
| `topics` | `name`, `subscriptions` |
| `service_accounts` | Account IDs |
| `iam` | `role` and `members`, added to the project's policy. A member without a prefix is a service account of the project. |
| `functions` | `name`, `runtime`, `entry_point`, `code`, `environment`; `topic` for a Pub/Sub trigger instead of HTTP |

## Oracle Cloud

`compartment` (an OCID) defaults to the tenancy, `region` to the one `mcle env` prints.

| Key | Entries |
|---|---|
| `buckets` | `name`, `objects` |
| `secrets` | `name`, `value`, `vault` (default `mcle-seed`; created with a key when missing) |
| `queues`, `topics` | Names |
| `groups` | Names |
| `users` | `name`, `groups` |
| `dynamic_groups` | `name`, `rule` |
| `policies` | `name`, `statements` |
| `functions` | `name`, `runtime` (such as `python3.11`), `handler`, `code`, `application` (default `mcle-seed`; created when missing), `memory`, `environment` |

## IBM Cloud

`instance` (default `mcle-seed`) names the Object Storage, Secrets Manager and Event Streams
instances and the Code Engine project that hold the resources. They are created when missing.
`region` defaults to `us-south`.

| Key | Entries |
|---|---|
| `buckets` | `name`, `objects` |
| `secrets` | `name`, `value`: arbitrary secrets |
| `topics` | `name`, `partitions`: Event Streams topics |
| `service_ids` | Names |
| `access_groups` | `name`, `members` (names of service IDs, or IAM IDs) |
| `policies` | `service_id` or `access_group`, `roles` (such as `Viewer` or `Writer`, or CRNs), `service`, `attributes` |
| `functions` | `name`, `runtime`, `code`, `main`, `environment` |

## Everything else

`requests` sends any HTTP request, after the sections above. Name the service with its own `host`:

```yaml
requests:
  - method: POST
    path: /v1/projects/demo/topics/events:publish
    headers:
      host: pubsub.googleapis.com
    body: {messages: [{data: aGVsbG8=}]}
```

`ai.rules` scripts model replies ([Model APIs](services/ai.md)).
