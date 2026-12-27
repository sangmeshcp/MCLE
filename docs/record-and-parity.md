# Recording a real cloud

`mcle record` writes down the calls a command makes to your real cloud account.
`mcle parity check` sends them to a fresh emulator and lists where it answers differently.
The design is [RFC 0019](https://github.com/sangmeshcp/MCLE/blob/main/rfcs/0019-record-and-parity.md).
Both commands are [Unreleased](../CHANGELOG.md#unreleased): 0.2.0 does not have them.

!!! warning
    `mcle record` uses your real account. The command it runs can create resources and cost
    money. MCLE itself never holds, asks for or signs with credentials.

## Record

Sign in to the cloud as you normally do, then:

```sh
mcle record --cloud aws --out sqs.jsonl -- python tests/parity/scenarios/sqs.py
```

The command prints which hosts it will record. Without a terminal it also needs `--yes`.

It runs a proxy on `127.0.0.1` and points the command at it with `HTTPS_PROXY` and a temporary
certificate authority. The authority's key stays in memory and is never installed. Requests and
responses pass to the cloud unchanged. The cloud is verified against `SSL_CERT_FILE`, or the
system's certificate file, and this cannot be turned off.

The program must use HTTP/1.1 and honour `HTTPS_PROXY` and one of the certificate variables.
gRPC and HTTP/2-only clients cannot be recorded; use a REST transport.

## What is kept

Only what a model of the service names. Models exist for:

| Cloud | Services |
|---|---|
| AWS | SQS, S3, IAM |
| Azure | Key Vault secrets and keys |
| Google Cloud | Secret Manager |
| OCI | Notifications topics |
| IBM Cloud | Resource Manager |

Every other host, including sign-in services, is passed through without being read. Members a
model does not name, error messages, `Authorization`, cookies, tokens and signatures are never
written, nor are checksums, which would let anyone test guesses at a secret. A body that is not text
is kept only as its length. Secrets become `<secret>`, identifiers become numbered placeholders such as
`<account:1>`, and a last scan refuses to write the file if something looks like a secret. It
names the member and not the value.

The OCI and IBM models, and parts of the Azure one, are written by hand from the public API
references and have not been compared with a real account.

## Record the built-in scenarios

The scenarios in `tests/parity/scenarios` create resources named `mcle-parity-<run>`, delete
those exact names at the end, and never list resources to delete them. Each needs permission for
the calls it names in its first lines. The values they store are dummies, and what they create
is free or costs a fraction of a cent.

### AWS

They need `boto3`.

1. Use an account meant for tests, with credentials for it in your environment or profile.
2. Choose a region: `export AWS_REGION=us-east-1`.
3. Record each one:

    ```sh
    mkdir -p tests/parity/aws
    for service in sqs s3 iam; do
      mcle record --cloud aws --out tests/parity/aws/$service.jsonl -- \
        python tests/parity/scenarios/$service.py
    done
    ```

4. If a scenario prints `NOT DELETED`, remove those resources by hand.
5. Check: `mcle parity check tests/parity/aws/sqs.jsonl`.
6. Read every line of each file before you commit it. A value your own scenario put in a name,
   tag or small body is kept.
7. Read your cloud's terms about publishing what its API returns before you publish a recording.

### The other clouds

Sign in as you normally do, set the variables and record. Steps 4 to 7 above apply here too.

```sh
mcle record --cloud <cloud> --out tests/parity/<cloud>/<service>.jsonl -- \
  python tests/parity/scenarios/<service>.py
```

| `<cloud>` `<service>` | Set | Needs | Permissions |
|---|---|---|---|
| `azure` `keyvaultdata` | `AZURE_KEYVAULT_URL` | `azure-identity`, `azure-keyvault-secrets`, `azure-keyvault-keys`; a sign-in `DefaultAzureCredential` finds | On the vault: Key Vault Secrets Officer and Key Vault Crypto Officer |
| `gcp` `secretmanager` | `GOOGLE_CLOUD_PROJECT` | `google-cloud-secret-manager`; application default credentials | `roles/secretmanager.admin` on a test project |
| `oci` `ons` | `OCI_COMPARTMENT_ID`, and `OCI_CONFIG_FILE` or `OCI_CLI_PROFILE` if not the default | `oci` | `manage ons-topics` in the compartment |
| `ibm` `resourcemanager` | `IBMCLOUD_ACCOUNT_ID`, `IBMCLOUD_API_KEY` | `ibm-platform-services` | Administrator on resource groups; an account that may create them |

- **Key Vault** does not create a vault: give the URL of a test vault that you already have.
  Secrets and keys are soft deleted, then the scenario purges the exact names it made. With
  purge protection on they cannot be purged: it prints `NOT DELETED` and the vault removes them
  when the retention period ends. A purge also needs the deletion to have finished, so the
  scenario waits 30 seconds first (`PARITY_SETTLE_SECONDS`). If the check then reports
  differences on `GetDeletedSecret` or `GetDeletedKey`, record again with a longer wait.
- **Secret Manager** uses the REST transport, which can be recorded. gRPC cannot.
- **OCI Notifications** creates one topic with no subscription, and waits 15 seconds for it to
  become active (`PARITY_SETTLE_SECONDS`).
- **IBM** creates one empty resource group. Some account types cannot create any.

The roles and account types in this table have not been tried on a real account.

## Differences

A difference is a fault in the emulator until shown otherwise. When it cannot be fixed, allow it
on that call, with a reason:

```json
{"service":"sqs","op":"GetQueueAttributes", ..., "allow":[{"path":"response.Attributes.x","why":"..."}]}
```

An allowance that matches nothing fails the check.

## L3

An operation is L3 when the recording `tests/parity/<cloud>/<service>.jsonl` has a successful
call of it and each error its scenario names, with no allowance. The scenario marks them:

```text
verifies(L3): aws/sqs: CreateQueue, GetQueueUrl!QueueDoesNotExist
```

`cargo xtask status` reads this. CI checks the recordings and never records.
