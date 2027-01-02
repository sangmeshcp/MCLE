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

## Publication

A pool with `publishCaCert` or `publishCrl` writes each authority's certificate and revocation
list (PEM, or DER with `encodingFormat`) to Cloud Storage: to `gcsBucket`, or to a bucket MCLE
makes in your project whose objects are public. `accessUrls` give the objects' download URLs,
issued certificates name them, and a revocation writes the list again. The writes are made as
the caller, so with IAM enforced the caller needs to create objects (and, without `gcsBucket`,
buckets). Objects in your own bucket are readable only as far as you make them so.

## Not supported

Cloud KMS keys and RSA-PSS; `userDefinedAccessUrls`; the daily republication of lists; certificate
policies, name constraints, OCSP servers, custom subject alternative names, RDN sequences,
SPIFFE subjects and CEL identity constraints.

With Terraform, give `x509_config.ca_options` on certificates and templates: the provider keeps
such a block in state even when neither the request nor the response has one, and then plans a
change.
