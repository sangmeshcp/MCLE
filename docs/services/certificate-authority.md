# Certificate Authority Service

The Google `privateca` service keeps CA pools whose authorities hold real keys and sign real
X.509 certificates, so a chain made here verifies with any TLS library.

## What works

- CA pools (Enterprise and DevOps tiers) with an issuance policy: allowed key types and
  issuance modes, maximum lifetime, backdating, baseline values, identity constraints and
  passthrough extensions. IAM policies on pools and templates.
- Root and subordinate authorities with RSA PKCS#1 2048, 3072 and 4096 or ECDSA P-256 and P-384
  keys; staging, enabling, disabling, deletion with its 30-day grace period and undeletion.
- A subordinate is activated by another authority of the service or by one outside it, from the
  signing request `fetch` returns. The chain is checked.
- Certificates from a signing request or from a `config`, with certificate templates. An
  Enterprise pool keeps them; a DevOps pool does not.
- Revocation, with a signed CRL for each authority read through `certificateRevocationLists`.

A certificate never outlives its authority: its lifetime is cut to fit.

## Not supported

Cloud KMS keys and RSA-PSS; publishing CA certificates and CRLs to Cloud Storage (a pool that
asks for it is refused, so certificates name no CRL or issuer URL); certificate policies, name
constraints, OCSP servers, custom subject alternative names, RDN sequences, SPIFFE subjects and
CEL identity constraints.

With Terraform, give `x509_config.ca_options` on certificates and templates: the provider plans a
change for a block the API does not return.
