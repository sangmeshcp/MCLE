# 0073: IBM Cloud clients for Kubernetes Service and watsonx.ai

Closes the `ibm/containers` and `ibm/watsonx` rows of [0070](0070-gcp-ibm-oci-depth.md). Its
other IBM rows stand.

## Clients

Both are test dependencies only, approved for that.

- `github.com/IBM-Cloud/container-services-go-sdk` (Apache-2.0) has no tagged release. It is
  pinned in `tests/sdk/go/go.mod` to `v0.0.0-20250409011111-61af13302654`.
- `ibm-watsonx-ai` 1.9.2 requires `ibm-cos-sdk<2.15`. It is pinned in
  `tests/sdk/requirements-watsonx.txt` and runs in the `sdk-watsonx` CI job. Its test file is
  `tests/sdk/watsonx_client.py`, a name `pytest tests/sdk` does not collect, so the main suite
  neither skips it nor fails to import it. The daily client canary also runs it with the newest
  release. It is not in the floor environment.

## Kubernetes Service

- The client's paths agree with `specs/ibm/api/containers.json`: its base URL ends in `/global`.
- The client has no call for `getRBACStatus`, which stays L1.
- Its v2 cluster shape carries the master's state only in `lifecycle`. MCLE sent that only with
  `--kubernetes`; it now always does. `masterState` and
  `masterHealth` take values IBM's API reference lists, with and without `--kubernetes`; the
  text of `masterStatus` (`Ready`) is not listed there [VERIFY].
- The client requires an `X-Auth-Refresh-Token` for `ApplyRBACAndGetKubeconfig` and an
  `X-Auth-Resource-Group` for `VpcCreateCluster`. MCLE ignores the first and does not log it.
- It discards the kubeconfig body, so its test checks status and content type. The content is
  checked over HTTP in `test_kubernetes.py`.
- `GetClusters` (`GET /v1/clusters`) has no route. It is recorded as a known gap.

## watsonx.ai

- The client is tested on the IBM Cloud path: its URL is `us-south.ml.cloud.ibm.com`, and it
  exchanges an API key at `iam.cloud.ibm.com`. It accepts only `https` URLs and picks the IAM
  and platform hosts from the URL, so the test reaches MCLE through the `mcle tf` proxy, with no
  change to the client. The proxy's own upstream is a closed port in the test.
- On that path the client looks spaces and projects up on
  `api.dataplatform.cloud.ibm.com`. The IBM adapter routes that host (and `dai.cloud.ibm.com`)
  to `ml`.
- `get_project` is new. `pm-20.project.read` is MCLE's own name, like the other actions.
- A space and a project report no `compute`. The client reads the first entry of a list that
  is present, and failed on the empty one. The project's `storage.type` is
  `bmcos_object_storage` [VERIFY]. A real space used for inference reports its Watson Machine
  Learning instance.
- The client wrote nothing under its home directory in the tests. It copies its credentials into
  environment variables of its own process.
- The Cloud Pak for Data path, run by hand for [0056](0056-ai-gateway.md), is not tested.
