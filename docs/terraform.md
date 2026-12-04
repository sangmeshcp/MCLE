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

## Supported providers

On every change, the 50 most-used resource types of each provider go through `init`, `apply`,
`plan` (which must show no changes) and `destroy`. Each run is checked against the current
provider major version and the previous one.

| Provider | Versions tested | Resource types passing |
|---|---|---|
| `hashicorp/aws` | 6.x, 5.x | 50 of 50 |
| `hashicorp/azurerm` | 5.x, 4.x | 50 of 50 |
| `hashicorp/google` | 8.x, 7.x | 50 of 50 |
| `oracle/oci` | 9.x, 8.x | 57 of 57, plus 18 examples from Oracle's published modules |
| `IBM-Cloud/ibm` | 2.x, 1.x | 50 of 50 |

The tested resource types are listed in
[`coverage/terraform/top50.toml`](../coverage/terraform/top50.toml), and the latest results per
type are in `coverage/terraform/results-<cloud>.json`. Resource types outside that list often
work too, because every operation in each provider's API specification is served at least at
L1. [STATUS.md](../STATUS.md) shows the level of each operation.

Provider-specific behavior is described in the decision records:

- AWS: [0009](decisions/0009-aws-protocols.md)
- Azure: [0017](decisions/0017-azurerm-terraform.md)
- Google Cloud: [0018](decisions/0018-google-terraform.md)
- OCI: [0019](decisions/0019-oci-terraform.md)
- IBM Cloud: [0020](decisions/0020-ibm-terraform.md)

## Running the fixture suite

Each tested resource type has a fixture at `tests/terraform/<cloud>/<type>.tf`. The fixture
names the API operations it must exercise, and the runner fails it if any of them wasn't
called. That check runs against the latest provider only. With `TF_PROVIDER_VERSION` set, an
older provider may call different operations, so only `apply`, `plan` and `destroy` must pass:

```sh
cargo build -p mcle-cli
python3 tests/terraform/run.py gcp                                # every fixture for one provider
python3 tests/terraform/run.py aws aws_s3_bucket aws_vpc          # selected resource types
TF_PROVIDER_VERSION="~> 7.0" python3 tests/terraform/run.py gcp   # an older provider major
python3 tests/terraform/modules.py oci                            # Oracle's module examples
```

The top of `tests/terraform/run.py` documents the other runner settings: provider mirror,
plugin cache, timeouts and expected failures.
