# Examples

One small flow per cloud that runs against MCLE with the official SDKs. Each program checks
its own result and runs under `--strict=L2`, so it fails if it relies on an operation MCLE
only partly emulates. CI runs all of them.

| Cloud | Flow | Python | Go | Node.js |
|---|---|---|---|---|
| AWS | SQS → Lambda → S3 | [aws/python](aws/python) | [aws/go](aws/go) | [aws/node](aws/node) |
| Azure | Queue storage → Azure Functions → Blob storage | [azure/python](azure/python) | [azure/go](azure/go) | [azure/node](azure/node) |
| Google Cloud | Pub/Sub → Cloud Functions → Cloud Storage | [gcp/python](gcp/python) | [gcp/go](gcp/go) | [gcp/node](gcp/node) |
| Oracle Cloud | Queue → Functions → Object Storage | [oci/python](oci/python) | — | — |
| IBM Cloud | Object Storage → Code Engine function → Object Storage | [ibm/python](ibm/python) | — | — |

[seed](seed) is a seed file for all five clouds ([guide](../docs/seeding.md)).

[build-tools](build-tools) has recipes for Make, Just, Turborepo, Nx, Pants and Buck2.

[module-upgrade](module-upgrade) tests that upgrading a Terraform module changes only what it
should, on all five clouds ([guide](../docs/terraform.md#module-upgrades)).

[crossplane](crossplane) has manifests that point Crossplane's AWS provider at MCLE. They have not
been run against a cluster.

[pulumi](pulumi) is a Pulumi program applied to MCLE ([guide](../docs/pulumi.md)).

[external-plugin](external-plugin) is a service built outside MCLE's workspace and added to it.

## Run one

```sh
cd aws/python
pip install -r requirements.txt
mcle run --strict=L2 -- python3 main.py
```

For Go use `go run .`, and for Node.js `npm ci` followed by `node main.js`. To run every
example of a language, use `./run.sh python`, `./run.sh go` or `./run.sh node`.

Function code runs as local processes, so `python3` or `node` must be on `PATH`, with the
libraries a Python function imports (`boto3`, `google-cloud-storage`) installed for that
`python3`.

The Go examples need Go 1.26 (Go downloads it when the installed version allows). The Go and
Node.js Azure examples rely on `SSL_CERT_FILE` and `NODE_EXTRA_CA_CERTS`, which `mcle run`
sets. Go honours `SSL_CERT_FILE` on Linux only, so on macOS trust the MCLE CA first
([HTTPS](../docs/configuration.md#https)).
