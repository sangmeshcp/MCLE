# 0017 — Running the azurerm provider against MCLE

Date: 2026-12-03 · Status: accepted

## Decision

- **Endpoints.** The provider reads a custom cloud from `metadata_host`: it fetches
  `https://<host>/metadata/endpoints?api-version=2022-09-01` and takes Resource Manager, the
  login endpoint and the Graph resource from it. The `arm` service serves that document
  (`Metadata_Endpoints`, MCLE-authored spec) pointing every endpoint at the emulator; DNS
  suffixes keep their public values. Detection routes `/metadata/endpoints` to Azure.
- **Credentials.** `use_msi = true` with `msi_endpoint = <emulator>/metadata/identity/oauth2/token`.
  The client-secret flow posts to `/<tenant>/oauth2/v2.0/token` without an Azure header, which
  detection cannot route (0016 known gaps); managed identity needs no tenant path.
- **TLS.** The provider only speaks HTTPS; `SSL_CERT_FILE` is the system roots plus the
  emulator CA (0007).
- **Sandboxes.** azurerm cannot send `x-mcle-sandbox` and has no access key, so the Terraform
  harness starts one emulator per fixture and uses the default sandbox.
- `resource_provider_registrations = "none"` skips registering every resource provider.
- **Generic ARM resources.** `AzureShaper` (protocol `arm`) serves upstream ARM specs through the
  generic CRUD engine: the request path is the resource id (stored lowercase), PUT replaces,
  PATCH merges (tags replace), `provisioningState` is `Succeeded`, and `defaults` hints fill
  computed properties. Services wrap it only for service behaviour: DNS zones get their SOA
  (and NS) record sets, Service Bus namespaces their default network rule set and root key,
  `listKeys` returns stable keys, deleting a parent deletes its children.
- **One resource group view.** Every Azure service stores records in the shared CRUD store
  keyed by ARM id, so `arm` lists and cascades a resource group's resources whichever service
  owns them. Types without a service still fall back to `arm`'s generic resource handling.
- **Data planes.** Data-plane URIs keep their public hosts (`https://<vault>.vault.azure.net/`,
  as ARM returns them), since `*.localhost` does not resolve for Go's resolver. The harness runs
  a CONNECT proxy that tunnels every host to the emulator and sets `HTTPS_PROXY` for
  apply/plan/destroy (init downloads providers directly); the gateway serves TLS for the SNI
  name and the Azure adapter routes by host: a request to `*.vault.azure.net` carries the
  service hint `vault`, which only `keyvaultdata` (`signing_name = "vault"`) answers. Users get
  the same by pointing `HTTPS_PROXY` at an equivalent tunnel; a built-in `mcle` proxy listener
  is a follow-up.
- **Long-running actions.** Custom actions whose spec declares 202 (Key Vault purge) answer
  202 with the `Azure-AsyncOperation`/`Location` headers; a 200 makes go-azure-sdk poll the
  action URL itself.
- **Taking over a type from `arm`.** When a service starts owning an ARM type that `arm`
  previously stored generically (record type `resource`), `AzureShaper` moves those records to
  the service's record type on its first CRUD call, so older snapshots keep working.
- **HTTP/2.** Go clients speak HTTP/2 over TLS and send the host only as `:authority`; the
  gateway adds it as a `host` header so services see it either way.
- **Blob storage.** `*.blob.core.windows.net` carries the hint `blob` (service `blob`). The blob
  spec tells operations on one path apart by query and header (`?comp=metadata`,
  `x-ms-blob-type: BlockBlob`), declared under `x-ms-paths`; the loader reads `x-ms-paths` and
  keeps those query tokens, and for data-plane requests the adapter adds the distinguishing
  headers as route keys. Blob bodies are not parsed as JSON. Containers are the `storage`
  service's records; Set Blob Properties clears content headers it does not resend, as Azure
  does (azurerm relies on this to keep `content_md5` empty).
