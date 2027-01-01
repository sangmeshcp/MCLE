# Terraform

`mcle tf` runs Terraform or OpenTofu against the emulator. Your configuration needs no
changes: no endpoint overrides, test credentials or special provider settings.

```sh
mcle tf -- init
mcle tf -- apply -auto-approve
mcle tf -- plan
mcle tf -- destroy -auto-approve
```

Plain provider blocks work as written:

```hcl
provider "aws" {
  region = "us-east-1"
}

provider "azurerm" {
  features {}
}

provider "google" {}
provider "oci" {}
provider "ibm" {}
```

## How it works

Most providers ignore endpoint variables, so `mcle tf` routes the provider's traffic to the
emulator instead:

1. It starts the emulator and a local HTTPS proxy, then runs `terraform` with `HTTPS_PROXY`
   set to that proxy.
2. The proxy sends connections for cloud hostnames, such as `management.azure.com` and
   `*.googleapis.com`, to the emulator. The emulator serves a certificate for each hostname
   from its local CA, which `mcle tf` makes trusted.
3. Other connections, such as the Terraform registry and provider downloads, go out as
   before. If you already use a proxy, they go through it (`HTTPS_PROXY` and `NO_PROXY` are
   honored).
4. `mcle tf` sets the credentials each provider needs. For OCI it generates an API signing key
   and a config file.

Emulator state is saved to `.mcle/state.json` when Terraform exits and loaded on the next run,
so separate `apply`, `plan` and `destroy` commands see the same resources. Delete the file to
start over.

| Option | Environment variable | Default | Description |
|---|---|---|---|
| `--state` | `MCLE_TF_STATE` | `.mcle/state.json` | Emulator state kept between runs. |
| `--terraform` | `TERRAFORM` | `terraform` | The binary to run, e.g. `tofu`. |

`mcle tf` also accepts the server options ([Configuration](configuration.md)) and the coverage
options ([Testing and CI](testing.md#coverage-report)).

> [!IMPORTANT]
> **macOS:** Terraform providers are Go programs, and on macOS Go reads only the system
> keychain, not `SSL_CERT_FILE`. Trust the MCLE CA once:
>
> ```sh
> mcle ca export --out mcle-ca.pem
> sudo security add-trusted-cert -d -r trustRoot -k /Library/Keychains/System.keychain mcle-ca.pem
> ```

The design is recorded in [decision 0021](decisions/0021-mcle-tf.md).

## AWS credentials and accounts

`mcle tf` sets `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` to `test`. The emulator does not
verify request signatures, so any credential values work. Resources are created in account
`000000000000` unless the provider assumes a role.

| Provider setting | Behavior |
|---|---|
| Static or environment credentials | Accepted whatever their values. |
| `assume_role { role_arn = ... }` | Works. The session belongs to the account in the role ARN, so resources and ARNs land in that account. The role does not need to exist. |
| `allowed_account_ids`, `forbidden_account_ids` | Checked against the caller's account: `000000000000`, or the assumed role's account. |
| `profile` | The profile must exist in a shared credentials or config file. See below. |
| Credentials read from Vault or another secrets store | Work if the provider can obtain values, since they are not verified. The secrets store itself is not emulated, so supply placeholder values for local runs. |

A configuration that names a profile fails with `failed to get shared config profile` unless
the profile is defined. Point `AWS_SHARED_CREDENTIALS_FILE` at a file with placeholder keys:

```sh
cat > mcle-credentials <<'EOF'
[prod]
aws_access_key_id = test
aws_secret_access_key = test
EOF
AWS_SHARED_CREDENTIALS_FILE=$PWD/mcle-credentials mcle tf -- apply -auto-approve
```

To keep production account IDs in `allowed_account_ids`, assume a role in that account, for
example in a provider block selected for local runs:

```hcl
provider "aws" {
  region              = "us-east-1"
  allowed_account_ids = ["123456789012"]

  assume_role {
    role_arn = "arn:aws:iam::123456789012:role/deploy"
  }
}
```

## Check a configuration

`mcle tf check` tests a root module in one run, in an emulator that it starts and stops itself:

1. `init`, `validate` and `plan` (the plan is also read as JSON).
2. `apply`, then a second `plan` that must be empty.
3. `terraform test`, when `*.tftest.hcl` or `*.tftest.json` files are in the directory or in `tests/`.
4. `destroy`, then a check that the emulator holds nothing that was not there before the apply.

```sh
mcle tf check --dir ./infra --artifacts-dir mcle-artifacts
```

The first step that fails ends the run. The exit status is Terraform's (2 when the second plan
shows changes), 1 for leftover state, or 10 for a `--strict` violation in an otherwise passing run.

`check` has its own options (`mcle tf check --help`; `mcle tf --help` does not list the subcommand):

| Option | Effect |
|---|---|
| `--dir DIR` | Root module to check. Default: the current directory |
| `--var k=v`, `--var-file FILE` | Passed to Terraform. Repeatable |
| `--no-init` | Skip `terraform init` |
| `--test`, `--no-test` | Run, or skip, `terraform test` |
| `--keep` | Do not destroy; save the emulator state to the `--state` file |
| `--allow-non-empty` | Accept leftover state after `destroy` |
| `--export-state FILE` | Write a state snapshot after the apply, before the destroy |

`--iam`, `--strict`, `--artifacts-dir`, `--artifacts` and `--terraform` work before or after
`check`. With an artifacts directory, the run writes `tf-check.json`, `tf-check.xml` (JUnit),
`plan.json` and `iam-audit.json` beside the usual [reports](testing.md#coverage-report).

Unlike the other `mcle tf` commands, `check` does not load the `--state` file: the emulator starts
empty unless `--state-import` or a seed is given.

## Check dependencies between states

`mcle tf deps` reads the states of services you have already applied and checks their dependencies.
It runs in CI without an emulator, and changes nothing.

```sh
terraform -chdir=network state pull > network.tfstate
terraform -chdir=app state pull > app.tfstate

mcle tf deps \
  --tfstate network=network.tfstate --config network=./network \
  --tfstate app=app.tfstate --config app=./app \
  --artifacts-dir mcle-artifacts
```

```text
FAIL stack-cycle: network, app need each other, so none can be applied first
    app needs network: data.terraform_remote_state.network reads the outputs of network
    network needs app: aws_lb.main uses app/aws_security_group.app in security_groups
FAIL dropped: app/aws_sqs_queue.jobs was applied after aws_s3_bucket.logs; the configuration no longer says so
```

| Finding | Meaning |
|---|---|
| `stack-cycle` | Two or more states need each other. Terraform cannot see this, and you could not create them again from nothing. |
| `cycle` | The configuration itself has a cycle. |
| `managed-twice` | The same resource is in two states. |
| `undeclared` | A resource uses another's ID or ARN without depending on it, for example as a hard-coded value. Terraform may create or destroy them in the wrong order. |
| `dropped` | The resource was applied after another one, but the configuration no longer says so: a `depends_on` or reference was removed. Needs `--config`. |
| `not-applied` | The configuration declares a dependency that the last apply did not have. Reported as a note; `--exact` makes it a failure. Needs `--config`. |

The exit status is 0, 1 when there is a failure, or 2 for input it cannot read. When there is no cycle
it also prints the order in which the states can be applied.

To stop a cycle before it is applied, give the plan of the service under review in place of its state:

```sh
terraform -chdir=app plan -out=app.tfplan
terraform -chdir=app show -json app.tfplan > app.json
mcle tf deps --tfstate network=network.tfstate --tfstate app=app.json
```

- `--tfstate [NAME=]FILE` takes `terraform state pull` output, or `terraform show -json` of a state
  or a plan.
- `--config NAME=DIR` must be a directory where `terraform init` has run with its backend. It is read
  with `terraform graph`.
- `--allow KIND` or `--allow KIND:STATE/ADDRESS` accepts a finding, e.g.
  `--allow dropped:app/aws_sqs_queue.jobs`.
- `--artifacts-dir` receives `tf-deps.json` and `tf-deps.xml` (JUnit).

States often hold secrets. The command reads only the files you name, sends nothing anywhere, and
prints addresses and attribute names, never values.

How it links resources, and what it can miss:

- A resource is recognized by its `id`, `arn`, `self_link` or `crn`. Short or plain names are ignored,
  because they can mean several things, so a service that refers to another only by name is not seen.
- A state that reads another with `terraform_remote_state` is recognized by its output names and
  values. Values that a plan shows as "known after apply" cannot be matched.
- A rule or policy resource can write one service's ID into another's resource. Such links are not
  dependencies; they are listed under `ignored_links` in the JSON report.

It does not create the applied services in the emulator. To test that a service works, use
[`mcle tf check`](#check-a-configuration).

## Terratest

The Go package `integrations/go/mcletf` gives a test its own emulator and the values that go into
Terratest's `terraform.Options`. It does not depend on Terratest.

```go
import (
	"github.com/sangmeshcp/MCLE/integrations/go/mcletest"
	"github.com/sangmeshcp/MCLE/integrations/go/mcletf"
)

func TestInfra(t *testing.T) {
	ctx := t.Context()
	sandbox := mcletf.Start(t) // stopped when the test ends
	opts := &terraform.Options{
		TerraformDir:    "../infra",
		TerraformBinary: sandbox.Terraform,
		EnvVars:         sandbox.EnvVars,
	}
	defer terraform.DestroyContext(t, ctx, opts)
	terraform.InitAndApplyContext(t, ctx, opts)

	sandbox.Client(t).AssertNoGaps(mcletest.L2)
}
```

This snippet, with a plan assertion added, was run once with Terratest 1.0.1, Terraform 1.17 and
the `aws` provider. CI does not build it, and it was not run with other providers.

`Start` runs `mcle run --proxy` ([Testing and CI](testing.md#sdks-and-clis-with-their-default-endpoints)),
so provider blocks stay as written, and the emulator keeps running between `apply` and `destroy`.
The test can inspect it in between: `sandbox.Client(t)` is an [mcletest](test-libraries.md#go)
client, and `sandbox.URL()` is the endpoint. Each sandbox is a separate process, so tests can use
`t.Parallel()`. `MCLE_ENDPOINT` is not used, because the proxy belongs to the process that
`Start` runs.

`mcle` comes from `MCLE_BIN` or `PATH`, and Terraform from `TERRAFORM` or `PATH` (or
`mcletf.WithTerraform("tofu")`). `mcletf.WithArgs` adds `mcle run` flags; with `--strict=L2` the
test fails if the run relied on an operation that is only partly emulated. The package needs MCLE
0.3.0 or later and a POSIX shell, so it does not run on Windows. On macOS, trust the MCLE CA as
above and set `MCLE_CA_DIR` to its directory.

## Module upgrades

A module upgrade test applies the old version, takes a snapshot, plans the new version and
compares the plan with the changes you expect. It catches a release that replaces or deletes a
resource by accident.

```go
mcletf.ModuleUpgrade{
	Root: "testdata/root", // calls the module with source = "./module", local state
	From: "testdata/v1",
	To:   "../modules/app",
	Want: mcletf.Changes{
		"module.app.aws_sqs_queue.jobs":     mcletf.Update,
		"module.app.aws_sns_topic.events":   mcletf.Replace,
		"module.app.aws_ssm_parameter.mode": mcletf.Delete,
		"module.app.aws_sqs_queue.failed":   mcletf.Create,
	},
}.Run(t)
```

`Run` does these steps:

1. Applies `From` and checks that a second plan is empty.
2. Saves the emulator state (`mcle state export`) and `terraform.tfstate`.
3. Restores both into a new emulator, then plans `To` with `-out` and reads it with
   `terraform show -json`.
4. Fails if any resource address has a different action than `Want`, or changes without being
   listed.
5. Applies `To` and checks that a second plan is empty.

The steps are also methods of a sandbox (`Run`, `Save`, `Load`, `Plan`), for example to keep a
snapshot of the released version and plan each change against it. A snapshot holds whatever
secrets the state holds. `mcletf.ParsePlan` reads plan JSON from any source, such as Terratest's
`InitAndPlanAndShowContext`.

[`examples/module-upgrade`](https://github.com/sangmeshcp/MCLE/tree/main/examples/module-upgrade)
has a module in two versions for each cloud.

## State backends

Terraform state can be kept in the emulator's S3 with `backend "s3"`, and read back with
`terraform_remote_state`. Backend blocks work as written, with virtual-hosted or path-style
bucket addressing. As on AWS, the state bucket must exist before `terraform init`. Create it from a
separate configuration that shares the same emulator state file (`--state`). Lock with
`use_lockfile = true`; a DynamoDB lock table (`dynamodb_table`, deprecated by Terraform) works
too.

```hcl
terraform {
  backend "s3" {
    bucket       = "tf-state"
    key          = "app/terraform.tfstate"
    region       = "us-east-1"
    use_lockfile = true
  }
}
```

The same settings go in the `config` block of a `terraform_remote_state` data source.

The `azurerm`, `gcs` and `oci` backends work the same way, and each refuses a second run
while one holds the lock: `azurerm` leases the state blob, `gcs` creates a lock object with a
generation precondition and `oci` creates one with `If-None-Match`. The storage must exist before
`terraform init`, here too:

```hcl
terraform {
  backend "azurerm" {
    storage_account_name = "tfstateacct"   # account and container created beforehand
    container_name       = "tfstate"
    key                  = "app.tfstate"
    access_key           = "bWNsZQ=="      # any base64 value
  }
}
```

```hcl
terraform {
  backend "gcs" {
    bucket = "tf-state"
    prefix = "app"
  }
}
```

```hcl
terraform {
  backend "oci" {
    bucket    = "tf-state"
    namespace = "<from `oci os ns get` against the emulator>"
    key       = "app.tfstate"
    region    = "us-ashburn-1"
  }
}
```

[`tests/terraform/backends.py`](https://github.com/sangmeshcp/MCLE/blob/main/tests/terraform/backends.py)
checks all four with two concurrent applies. It passes credentials in the backend block
(`access_token` for `gcs`, `auth = "APIKey"` with the key settings for `oci`, `access_key` for
`azurerm`); Microsoft Entra ID authentication of the `azurerm` backend and the `oci` backend
reading `OCI_CONFIG_FILE` are not tested.

To run a configuration whose backend points at real cloud storage, add an override file in
the CI job instead of editing the configuration. Terraform merges `*_override.tf` files over
the rest, so this keeps state in a local file:

```sh
printf 'terraform {\n  backend "local" {}\n}\n' > backend_override.tf
```

## Continuous integration

`mcle tf` starts and stops the emulator itself, so a CI job only installs `mcle` and Terraform.
Steps in the same job share `.mcle/state.json`. A CircleCI job that applies the configuration,
fails on drift and destroys everything:

```yaml
version: 2.1

jobs:
  terraform-emulated:
    docker:
      - image: cimg/base:current
    steps:
      - checkout
      - run:
          name: Install Terraform and MCLE
          command: |
            curl -fsSLo /tmp/tf.zip https://releases.hashicorp.com/terraform/1.10.5/terraform_1.10.5_linux_amd64.zip
            sudo unzip -o /tmp/tf.zip terraform -d /usr/local/bin
            curl -fsSL https://github.com/sangmeshcp/MCLE/releases/download/v0.2.0/mcle-0.2.0-x86_64-unknown-linux-musl.tar.gz \
              | sudo tar -xz --strip-components=1 -C /usr/local/bin --wildcards '*/mcle'
      - run:
          name: Apply, check for drift, destroy
          command: |
            printf 'terraform {\n  backend "local" {}\n}\n' > backend_override.tf
            mcle tf -- init -input=false
            mcle tf -- apply -auto-approve -input=false
            mcle tf -- plan -input=false -detailed-exitcode
            mcle tf -- destroy -auto-approve -input=false

workflows:
  test:
    jobs:
      - terraform-emulated
```

`plan -detailed-exitcode` exits with 2 when the plan shows changes, so the job fails if a
resource drifts after `apply`. For GitHub Actions, see [Testing and CI](testing.md#github-actions);
the install step is the same.

## Supported providers

Each resource type with a fixture goes through `init`, `apply`, `plan` (which must show no
changes) and `destroy`. CI runs the AWS and Azure fixtures on every change. A daily job runs
all five providers, against both the current and the previous major version.

| Provider | Versions tested | Fixtures passing | Of the [most-used 50](../coverage/terraform/top50.toml) |
|---|---|---|---|
| `hashicorp/aws` | 6.x, 5.x | 170 of 170 | 50 |
| `hashicorp/azurerm` | 5.x, 4.x | 63 of 63 | 50 |
| `hashicorp/google` | 8.x, 7.x | 64 of 64 | 50 |
| `oracle/oci` | 9.x, 8.x | 60 of 60, plus 18 examples from Oracle's published modules | 50 |
| `IBM-Cloud/ibm` | 2.x, 1.x | 59 of 59 | 49 |
| `Azure/azapi` | 2.x | `azapi_resource`, `azapi_update_resource`, `azapi_resource_action`, and the `azapi_resource` and `azapi_resource_list` data sources | |

The counts are from the latest recorded run against the current major version.

`ibm_function_namespace` left the IBM list on 2026-12-28: IBM withdrew the Cloud Functions
service, so MCLE does not emulate it (see [0077](decisions/0077-ibm-terraform-types.md)).
`ibm_code_engine_function` took its place. The fixtures for `ibm_cis_domain`,
`ibm_cis_dns_record`, `ibm_container_vpc_cluster`, `ibm_container_vpc_worker_pool`,
`ibm_database`, `ibm_event_streams_topic` and `ibm_logs_router_target` have been run with
provider 1.x only so far.

`ibm_event_streams_topic` creates its topic over the Kafka protocol, so it needs the Kafka port
(it fails under `--no-kafka`). The topic is in MCLE's one Kafka broker, in the default sandbox.

`azapi` sends each resource to Azure Resource Manager at the API version named in its `type`,
for example `Microsoft.Storage/storageAccounts@2023-05-01`. A resource works when MCLE serves
that resource type at that API version; [STATUS.md](../STATUS.md) lists them.

The latest results per type are in `coverage/terraform/results-<cloud>.json`. Resource types
without a fixture often work too: operations in each service's vendored specification are
either emulated or answer as not implemented, and [STATUS.md](../STATUS.md) shows the level of
each one.

Provider-specific behavior is described in the decision records:

- AWS: [0009](decisions/0009-aws-protocols.md)
- Azure: [0017](decisions/0017-azurerm-terraform.md)
- Google Cloud: [0018](decisions/0018-google-terraform.md)
- OCI: [0019](decisions/0019-oci-terraform.md)
- IBM Cloud: [0020](decisions/0020-ibm-terraform.md) and [0077](decisions/0077-ibm-terraform-types.md)

## Running the fixture suite

Each tested resource type has a fixture at `tests/terraform/<cloud>/<type>.tf`. The fixture
names the API operations it must exercise, and the runner fails it if any of them wasn't
called. That check runs against the latest provider only. With `TF_PROVIDER_VERSION` set, an
older provider may call different operations, so only `apply`, `plan` and `destroy` must pass.
A fixture for a type that an older provider lacks says so (`# needs: hashicorp/aws >= 6.23.0`)
and is then reported as N/A:

```sh
cargo build -p mcle-cli
python3 tests/terraform/run.py gcp                                # every fixture for one provider
python3 tests/terraform/run.py aws aws_s3_bucket aws_vpc          # selected resource types
TF_PROVIDER_VERSION="~> 7.0" python3 tests/terraform/run.py gcp   # an older provider major
python3 tests/terraform/modules.py oci                            # Oracle's module examples
```

The top of `tests/terraform/run.py` documents the other runner settings: provider mirror,
plugin cache, timeouts, parallel jobs (`TF_JOBS`) and expected failures.
