# 0054: End-user identity, what is not confirmed against live clouds

## Context

RFC 0010 was built from the published API descriptions, AWS's and Google's documentation and
the behaviour of client libraries. No live account was available.

## Confirmed with client libraries

- `pycognito` completes SRP sign-in (40 of 40 users, with a client secret) against MCLE.
- `firebase-admin` in emulator mode creates, updates, lists and deletes users, verifies MCLE's
  signed ID tokens (with `check_revoked`) and builds action links.
- API Gateway's JWT authorizer in MCLE accepts Cognito ID and access tokens.

These two checks used a throwaway virtualenv: neither library is a test requirement.

## Not confirmed

- Cognito error codes and messages, challenge parameters, the claims of each token, and which
  operations `PreventUserExistenceErrors` changes.
- The shape of the OAuth error responses, and the hosted login page.
- Trigger event and response fields beyond those the tests use.
- Identity pool trust evaluation and error codes; AWS also scopes down guest credentials,
  which MCLE does not.
- Identity Platform's error strings for members it refuses; the emulator's `oobCodes` shape.
- Identity Platform answers unknown addresses as a project with email enumeration protection
  does (`INVALID_LOGIN_CREDENTIALS`). The Firebase emulator itself says `EMAIL_NOT_FOUND`.

## Choices

- The engine is `engines/directory`, used directly by the facades. RFC 0010 sketches a
  `DirectoryEngine` trait in `mcle-sdk`; none was added, so the public SDK API gained only
  `CloudAdapter::sandbox_hint`.
- A sandbox hint that is an access key is resolved through the sandbox registry, so a Firebase
  API key can name a sandbox. An unknown key is ignored.
- Lambda triggers are invoked as the account: the `cognito-idp` resource permission on the
  function is not checked.
- Firebase ID tokens are always signed; the Admin SDK skips verification in emulator mode, so
  there is no need for unsigned ones. Unsigned custom tokens are not accepted.
- Cognito issuers are MCLE's own URL unless `MCLE_EXACT_ISSUERS=1`. Firebase's issuer is
  always Google's, because every verifier requires it.

## Entra

- Not confirmed against a live tenant: AADSTS codes, Graph error codes, the Graph app role ids,
  whether client credentials needs a service principal (MCLE does not require one), and token
  claims. No official Graph SDK is a test requirement: the tests use MSAL, azure-identity and
  REST.
- Graph permissions are judged in the Azure evaluator from the server's app role assignments,
  not from the token's `roles`, so no core change was needed. Delegated permissions would need
  the user's directory roles as well, which are not modelled: they are refused.
- Graph requires a token MCLE signed. Other Azure APIs keep reading unsigned tokens, so this is
  not a security boundary for them.
- Redirect URIs match exactly. Entra ignores the port of a loopback redirect; MCLE does not.
