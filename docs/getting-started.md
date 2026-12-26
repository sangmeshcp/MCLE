# Getting started

This guide starts the emulator and connects each cloud's tools to it. It assumes `mcle` is
installed ([Installation](installation.md)).

## Start the emulator

```sh
mcle start
```

MCLE listens on `localhost:4700` and serves all five clouds on that one port, over HTTP and
HTTPS. It tells requests apart by their hosts, paths and headers, so every client uses the
same endpoint.

### In the background

`mcle start -d` returns once the emulator is ready and prints its endpoint and process ID.
`mcle exec` then runs any command with the client settings, so no shell setup is needed:

```sh
mcle start -d
mcle exec -- aws s3 ls
mcle exec -- terraform version
mcle status
mcle logs -f
mcle stop
```

The command's exit code and signals are passed through. `--name` runs more than one
instance; give the others their own ports, for example `--port 0`. Background instances are
supported on Linux and macOS.

If something does not connect, `mcle doctor` checks for busy ports, proxy settings that
capture `localhost`, certificate trust, the clock and the optional tools, and prints a fix for
each problem. `mcle services aws/s3` lists what each operation of a service emulates.

### In the foreground

With `mcle start` running, export in another shell the settings the clients need:

```sh
eval "$(mcle env)"
```

`mcle env` prints:

- Endpoint variables each SDK honors, such as `AWS_ENDPOINT_URL` and `OCI_SERVICE_ENDPOINT`.
- Test credentials, such as `AWS_ACCESS_KEY_ID` and `AZURE_CLIENT_SECRET`.
- Default account identifiers, such as `AZURE_SUBSCRIPTION_ID`, `GOOGLE_CLOUD_PROJECT` and
  `OCI_TENANCY`.
- Variables that make the HTTPS certificate trusted, such as `SSL_CERT_FILE` and
  `REQUESTS_CA_BUNDLE` (see [HTTPS](configuration.md#https)).

Use `mcle env --cloud aws` for one cloud only.

Instead of a long-running emulator, you can also wrap a single command. `mcle run` starts MCLE on a
free port, exports the same variables, runs the command and stops:

```sh
mcle run -- python app.py
```

The examples below use Python. Each SDK reads the same settings, and the variables `mcle env`
prints apply to every language the cloud supports.

## AWS

Every AWS SDK and the AWS CLI honor `AWS_ENDPOINT_URL`, so no code changes are needed:

```python
import boto3

s3 = boto3.client("s3")
s3.create_bucket(Bucket="demo")
s3.put_object(Bucket="demo", Key="hello.txt", Body=b"hello")
print(s3.get_object(Bucket="demo", Key="hello.txt")["Body"].read())
```

```sh
aws secretsmanager create-secret --name db-password --secret-string s3cr3t
aws secretsmanager get-secret-value --secret-id db-password --query SecretString
```

For raw HTTP calls, address S3 path-style: `http://localhost:4700/<bucket>/<key>`.

## Azure

Azure Resource Manager and Entra ID are served over HTTPS, because the Azure identity
libraries (MSAL) refuse plain HTTP. Point the credential's authority and the client's base URL
at the emulator:

```python
import os

from azure.identity import ClientSecretCredential
from azure.mgmt.resource.resources import ResourceManagementClient

credential = ClientSecretCredential(
    os.environ["AZURE_TENANT_ID"],
    os.environ["AZURE_CLIENT_ID"],
    os.environ["AZURE_CLIENT_SECRET"],
    authority=os.environ["AZURE_AUTHORITY_HOST"],
    disable_instance_discovery=True,
)
client = ResourceManagementClient(
    credential,
    os.environ["AZURE_SUBSCRIPTION_ID"],
    base_url=os.environ["AZURE_RESOURCE_MANAGER_ENDPOINT"],
    credential_scopes=["https://management.azure.com/.default"],
)
client.resource_groups.create_or_update("demo", {"location": "eastus"})
```

Data-plane services identify the resource by hostname, e.g. `https://<vault>.vault.azure.net`
for Key Vault. A data-plane client pointed at the HTTPS endpoint itself works against a vault
named `localhost`. Pass the MCLE CA bundle as `connection_verify`, which `mcle env` exports as
`REQUESTS_CA_BUNDLE`. [`mcle tf`](terraform.md) routes the real hostnames to the emulator
automatically.

ARM templates deploy at resource group scope for the
[listed resource types](services/arm-deployments.md); anything else fails before a resource is
created.

## Google Cloud

Firestore, Datastore, Pub/Sub, Secret Manager, Cloud KMS, Cloud Tasks, Logging, Monitoring and
Trace work over gRPC, the clients' default, and over REST. Other services are REST only. Requests need no credentials unless you turn on IAM enforcement. With the REST
transport, point the client at the emulator:

```python
import os

from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import secretmanager

client = secretmanager.SecretManagerServiceClient(
    transport="rest",
    credentials=AnonymousCredentials(),
    client_options=ClientOptions(api_endpoint=os.environ["MCLE_ENDPOINT"]),
)
project = os.environ["GOOGLE_CLOUD_PROJECT"]
secret = client.create_secret(
    parent=f"projects/{project}",
    secret_id="db-password",
    secret={"replication": {"automatic": {}}},
)
client.add_secret_version(parent=secret.name, payload={"data": b"s3cr3t"})
print(client.access_secret_version(name=f"{secret.name}/versions/latest").payload.data)
```

`mcle env` also sets these:

- `STORAGE_EMULATOR_HOST` for Cloud Storage, and `STORAGE_EMULATOR_HOST_GRPC` for the Go
  client in gRPC mode ([see below](#grpc)).
- `PUBSUB_EMULATOR_HOST`, `FIRESTORE_EMULATOR_HOST` and `DATASTORE_EMULATOR_HOST` for Pub/Sub,
  Firestore and Datastore ([see below](#grpc)).
- `GCE_METADATA_HOST` for the metadata server.
- The `gcloud` endpoint overrides.

### gRPC

gRPC is served on the same port as REST, in cleartext and over TLS, and both transports share
state, IAM, faults, sandboxes and `--strict`. With `PUBSUB_EMULATOR_HOST` set, the default
Python Pub/Sub client connects with no other setting, including `subscribe()`:

```python
import os

from google.cloud import pubsub_v1

publisher = pubsub_v1.PublisherClient()
publisher.create_topic(name=f"projects/{os.environ['GOOGLE_CLOUD_PROJECT']}/topics/jobs")
```

With `FIRESTORE_EMULATOR_HOST` set, `google.cloud.firestore.Client()` connects the same way,
including `on_snapshot`. A listener whose resume token is presented again gets its target reset
and sent in full.

`google.cloud.datastore.Client()` uses `DATASTORE_EMULATOR_HOST` the same way. Secret Manager,
Cloud KMS, Cloud Tasks, Logging, Monitoring and Trace have no emulator variable, so give their
clients a channel. For Secret Manager:

```python
import os

import grpc
from google.cloud import secretmanager
from google.cloud.secretmanager_v1.services.secret_manager_service.transports import (
    SecretManagerServiceGrpcTransport,
)

channel = grpc.insecure_channel(os.environ["MCLE_ENDPOINT"].split("://")[1])
client = secretmanager.SecretManagerServiceClient(
    transport=SecretManagerServiceGrpcTransport(channel=channel)
)
```

Cloud Storage serves `google.storage.v2` too, over the same buckets and objects as the JSON API.
The Go client's `storage.NewGRPCClient` connects with `STORAGE_EMULATOR_HOST_GRPC`, which `mcle
env` sets. The Python gRPC client takes a channel:

```python
import os

import grpc
from google.cloud import _storage_v2
from google.cloud._storage_v2.services.storage.transports import StorageGrpcTransport

channel = grpc.insecure_channel(os.environ["MCLE_ENDPOINT"].split("://")[1])
client = _storage_v2.StorageClient(transport=StorageGrpcTransport(channel=channel))
```

Emulator-mode clients send no credential, so `--iam enforce` denies them once a policy applies.
Any other gRPC method fails with `UNIMPLEMENTED` and is recorded as L0. For a service with a
REST API, use the client's REST transport and remove the service's `*_EMULATOR_HOST` variable,
which forces gRPC.

## Oracle Cloud Infrastructure

OCI clients sign every request with an API key. MCLE reads the signature but doesn't check it,
so any RSA key works:

```sh
mkdir -p ~/.oci && openssl genrsa -out ~/.oci/mcle-key.pem 2048
```

```python
import os

import oci

config = {
    "tenancy": os.environ["OCI_TENANCY"],
    "user": "ocid1.user.oc1..mcle",
    "fingerprint": "00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00",
    "key_file": os.path.expanduser("~/.oci/mcle-key.pem"),
    "region": os.environ["OCI_REGION"],
}
client = oci.object_storage.ObjectStorageClient(config, service_endpoint=os.environ["OCI_SERVICE_ENDPOINT"])
namespace = client.get_namespace().data
client.create_bucket(
    namespace,
    oci.object_storage.models.CreateBucketDetails(name="demo", compartment_id=config["tenancy"]),
)
```

## IBM Cloud

Point both the service URL and the IAM token URL at the emulator. Any API key is accepted:

```python
import os

from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import ResourceControllerV2

endpoint = os.environ["MCLE_ENDPOINT"]
client = ResourceControllerV2(authenticator=IAMAuthenticator(os.environ["IBMCLOUD_API_KEY"], url=endpoint))
client.set_service_url(endpoint)
instance = client.create_resource_instance(
    name="secrets",
    target="us-south",
    resource_group="default",
    resource_plan_id="secrets-manager-standard",
).get_result()
```

Instance-scoped services, such as Secrets Manager at
`https://<instance>.<region>.secrets-manager.appdomain.cloud`, identify the instance by its
hostname. Through the endpoint, send that hostname in the `Host` header.

## See what your code did

```sh
mcle inspect requests      # recent API calls
mcle inspect messages      # what is in queues and streams, without consuming it
mcle inspect invocations   # function calls, payloads and results
```

See [Inspection](configuration.md#inspection).

## Next steps

- [Testing and CI](testing.md): isolate tests, inject faults and fail builds on coverage gaps.
- [Terraform](terraform.md): run `terraform` against the emulator.
- [Configuration](configuration.md): every flag and environment variable.
- [STATUS.md](../STATUS.md): the services and operations available for each cloud.
