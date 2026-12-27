# 0076: Google identity claims, project numbers and function catch-all routes

Date: 2026-12-27.

## Choices

- A project's number is `mcle_cloud_gcp::project_number(id)` everywhere, including the metadata
  server. It is derived from the ID, so it needs no stored state.
- An ID token's `sub` and `userinfo`'s `sub` are the service account's `uniqueId` when IAM has the
  account, otherwise 21 digits derived from the email.
- `generateIdToken` adds `email` and `email_verified` only with `includeEmail`.
- Metadata identity tokens and the JWT bearer grant keep carrying both. [VERIFY] which
  `format` of the metadata identity endpoint carries `email` on Compute Engine; Google's page on
  verifying instance identity could not be read from the build environment.
- `/oauth2/v2/tokeninfo` is in the MCLE excerpt `specs/gcp/api/oauth2.json`, with the members of
  the `Tokeninfo` schema of the oauth2 v2 discovery document. `email` and `verified_email` need the
  email scope, as that schema says. `issued_to` and `audience` are the email, as `azp` and `aud`
  are on `/tokeninfo`. [VERIFY] against Google, which may name a client ID.
  The discovery document declares POST only, so GET is L1.
- The Cloud Run and Cloud Functions catch-all routes require the query key `mcle.functionHost`,
  which the Google adapter adds for `*.run.app` and `*.cloudfunctions.net` hosts. Without it any
  unknown path on a shared host was recorded as a function call. An MCLE excerpt names the key in
  `flatPath` as `path?key`.
