# Reference apps

The apps need the `main` branch: build `mcle` from source. 0.2.0 does not have everything they
use ([Unreleased](../CHANGELOG.md#unreleased)).

[`examples/reference-app`](../examples/reference-app) holds one small application for each
cloud: an HTTP service and a worker, written with the cloud's own Python SDKs and provisioned
by Terraform with least-privilege IAM. Use one as a starting point, or to see how the pieces of
a cloud work together on MCLE.

Each app reads config and a secret, stores an object, passes its event through a queue or
topic to a function, streams it through Kafka, writes it to a key-value store and a relational
database, and sends logs and metrics.

```sh
export MCLE_EXTERNAL_POSTGRES_URL=postgres://postgres:secret@localhost:5432/postgres
pip install -r examples/reference-app/aws/requirements.txt
examples/reference-app/run.sh aws      # or azure, gcp, oci, ibm
```

The run uses `--iam enforce --strict=L2`, and CI runs all five. IBM's logs and metrics are the
one part checked without `--strict`. What each app uses, and where MCLE differs from the
cloud, is in its README: [AWS](../examples/reference-app/aws),
[Azure](../examples/reference-app/azure), [GCP](../examples/reference-app/gcp),
[OCI](../examples/reference-app/oci) and [IBM](../examples/reference-app/ibm). See also
[the runner](../examples/reference-app/README.md).

## Running an app inside `mcle tf`

`mcle tf` runs any command, not only Terraform: with `--terraform python3 -- app.py`, the
program gets the same HTTPS proxy and CA as a provider, so its SDKs can keep the cloud's real
host names.
