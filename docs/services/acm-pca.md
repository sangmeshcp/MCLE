# Private CA

The `acm-pca` service keeps certificate authorities that hold real keys and sign real X.509
certificates, so a chain made here verifies with any TLS library.

## What works

- Root and subordinate authorities with RSA 2048, 3072 and 4096 or ECDSA P-256 and P-384 keys.
- The signing request of an authority, issuing its certificate (a pending root signs its own),
  and `ImportCertificateAuthorityCertificate`, which checks the key and the chain.
- `IssueCertificate` from a CSR whose signature verifies, with the V1 templates
  `RootCACertificate`, `SubordinateCACertificate_PathLen0` to `3`, `EndEntityCertificate`,
  `EndEntityServerAuthCertificate`, `EndEntityClientAuthCertificate`,
  `CodeSigningCertificate` and `OCSPSigningCertificate`. Subject and subject alternative names
  come from the request.
- Revocation, disabling, deletion with a restore window, tags and ACM permissions.

## Not supported

CRL distribution and OCSP (turning them on is refused), audit reports, resource policies,
passthrough templates, `ApiPassthrough`, custom subject attributes, and issuing through ACM.
