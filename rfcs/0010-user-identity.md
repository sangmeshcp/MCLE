# RFC 0010: End-user identity (Cognito, Identity Platform / Firebase Auth, Entra apps)

- Status: accepted and implemented; differences are recorded in docs/decisions/0054
- Author: Sangamesh patil
- Affects: new `engines/directory` and its `mcle-sdk` trait, `mcle-identity` (RS256 signer),
  `mcle-sdk` (`CloudAdapter` sandbox hint), `clouds/{aws,gcp,azure}`, new and existing facades.
  Extends DESIGN §9 and §12.3, which cover workload identity only. Plan item W2.6.

## Motivation

Application code signs up and signs in its own users, then validates their tokens. MCLE has no
user pool of any kind. Workload identity exists, but its tokens cannot be validated:
`clouds/azure/src/tokens.rs` and `clouds/gcp/src/tokens.rs` issue unsigned JWTs, and the Entra
discovery document advertises a `jwks_uri` that no operation serves. IBM's access tokens are
signed, with `mcle_identity::JwtSigner` (ES256).

## Design

### One engine

Users, credentials, sessions and clients are semantics, so they live in `engines/directory`:

```rust
pub struct PoolRef(pub String);            // cognito pool, Firebase project/tenant, Entra tenant
pub struct User {
    pub id: String, pub username: String, pub attributes: BTreeMap<String, String>,
    pub password: Option<PasswordHash>, pub status: UserStatus, // Unconfirmed|Confirmed|MustReset|Disabled
    pub groups: Vec<String>, pub mfa: MfaSetting, pub created: OffsetDateTime,
}
pub struct Client { pub id: String, pub secret: Option<SecretHash>, pub redirect_uris: Vec<String>,
                    pub grants: Vec<Grant>, pub ttl: TokenTtl }
pub enum Credential<'a> { Password(&'a str), Srp(SrpProof<'a>), Code(&'a str),
                          Refresh(&'a str), Federated(Value), ClientSecret(&'a str) }
pub enum AuthStep { Signed(Session), Challenge(Challenge) }
pub enum DirectoryError { UserNotFound, UserExists, BadCredential, NotConfirmed,
                          PolicyViolation(String), CodeExpired, CodeMismatch, Disabled }
pub trait DirectoryEngine: Engine {
    fn put_user(&self, sb: &SandboxId, pool: &PoolRef, u: NewUser) -> Result<User, DirectoryError>;
    fn authenticate(&self, sb: &SandboxId, pool: &PoolRef, client: &str, c: Credential)
        -> Result<AuthStep, DirectoryError>;
    fn issue_code(&self, sb: &SandboxId, pool: &PoolRef, p: Purpose, user: &str) -> Code;
    fn revoke(&self, sb: &SandboxId, pool: &PoolRef, refresh: &str);
    // plus get/list/update/delete for users, groups and clients
}
```

Facades map errors (`NotAuthorizedException`, `INVALID_PASSWORD`, `AADSTS50126`) and claims.
State lives in the `StateStore` through `Store<T>`; codes and token expiry use the MCLE clock,
so tests can advance them. IDs and codes come from `IdGen`, so they follow `MCLE_SEED`.

### Signing

`mcle-identity` gains `RsaSigner { generate(kid), sign(claims), jwk() }` beside `JwtSigner`.
All three products' verifiers expect RS256 [VERIFY per SDK]. `ring` cannot generate RSA keys,
so this uses `rsa`, already a workspace dependency (RustCrypto, DESIGN §20). Keys are generated
on first use, one per issuer, never at start-up, and served as JWKS.

### Surfaces

**AWS Cognito** (`services/aws/cognitoidp`, `cognitoidentity`): pool, client, group and admin
operations; `SignUp`, `ConfirmSignUp`, `InitiateAuth`, `RespondToAuthChallenge` with
`USER_PASSWORD_AUTH`, `USER_SRP_AUTH` (Amplify's default), refresh and client credentials; the
`/oauth2/*` and `/login` endpoints; `/{poolId}/.well-known/{jwks.json,openid-configuration}`.
Pool ids contain `_`, which S3 bucket names cannot, so these paths do not collide with S3.
Identity pools (`GetId`, `GetCredentialsForIdentity`) mint credentials through the same
session store as STS (`clouds/aws/src/sessions.rs`), so the role is evaluated by IAM.
Lambda triggers are invoked through `Functions::invoke_target("aws:lambda", …)`.

**Identity Platform / Firebase Auth** (`services/gcp/identitytoolkit`): `accounts:signUp`,
`signInWithPassword`, `lookup`, `update`, `delete`, `sendOobCode`, `securetoken` refresh, the
admin project routes, and the emulator's `/emulator/v1/projects/{p}/…` routes (clear users,
read codes), so `FIREBASE_AUTH_EMULATOR_HOST` works. Emulator-mode SDKs call
`/identitytoolkit.googleapis.com/v1/…`; `GcpAdapter::normalize_head` rewrites that prefix the
same way as RFC 0005. In emulator mode the SDKs expect unsigned ID tokens [VERIFY against
`firebase-tools` behaviour and Admin SDKs]; direct REST clients get RS256.

**Entra applications through Microsoft Graph** (`services/azure/graph`): applications, service
principals, password credentials, app roles and assignments, users, groups, under `/v1.0`.
`services/azure/entra` gains the missing keys route, `authorize` (code with PKCE), device code
and `userinfo`, all on the engine. Graph applications and `managedidentity` principals are one
record per `appId`: `tokens::object_id` stays the id rule, so RBAC assignments keep matching.

Compatibility rule: an unregistered `client_id` with any non-empty secret still gets a token,
as `DefaultAzureCredential` tests rely on today. A **registered** application is checked
strictly (secret, redirect URI, grant), which is where wire parity matters.

### Core and cloud separation

The engine knows nothing about a cloud: pools, users, grants and claims are data. It depends
only on `mcle-sdk` and `mcle-identity`. Claim names, issuers, error shapes and routes are in
facades and adapters. SRP's group and HKDF labels are Cognito's, so that exchange is verified
in the Cognito facade, over an engine-held verifier [VERIFY protocol against AWS SDK source].

### IAM, coverage, faults, sandboxes

- Public operations (`SignUp`, `InitiateAuth`, `accounts:signUp`, token endpoints) declare a
  `none:` action, as the pipeline already supports. Admin operations declare real actions
  (`cognito-idp:AdminCreateUser`, `firebaseauth.users.create`).
- Graph authorizes by application permissions, not Azure RBAC. The Azure evaluator checks
  `Application.ReadWrite.All` and similar against the token's `roles` / `scp`; ops declare
  them as `iam_action`, and they are added to `specs/azure/iam/`. Under `audit`, as usual,
  nothing is blocked.
- Faults and coverage apply through the pipeline without change.
- **Sandboxes need one addition.** Public calls carry no cloud credential, so
  `resolve_sandbox` would put them all in `default`. Generated client ids (and Firebase API
  keys given as a sandbox access key) carry the sandbox, and the adapter reads it:

```rust
pub trait CloudAdapter {
    /// Sandbox named by the request itself, for calls without a credential.
    fn sandbox_hint(&self, head: &RequestHead, body: &Value) -> Option<SandboxId> { None }
}
```

  It never overrides `x-mcle-sandbox` or a sandbox credential, and an unknown sandbox is
  ignored.

### Security

- Private keys are created per instance, held in memory, and excluded from `state export`
  and logs. No fixed test key is shipped.
- Passwords and client secrets are stored as salted PBKDF2 hashes (`ring`); SRP stores the
  verifier. Coverage and request logs never record bodies or tokens.
- Nothing is sent anywhere: confirmation and reset codes are captured for `/_mcle/mailbox`
  (W2.2). External sign-in providers are not contacted; a presented ID token is read through
  `federated_claims`, verified when `MCLE_OIDC_JWKS` is set.
- Redirects go only to registered URIs. The login page HTML-escapes everything it echoes.
- Tokens are for local tests; issuers default to MCLE's own base URL so they cannot be mistaken
  for real ones.

## Specs and licences

- Cognito: `aws/api-models-aws`, Apache-2.0 (LICENSE checked); the OAuth endpoints are
  MCLE-authored.
- Identity Toolkit and Secure Token: Discovery documents from
  `googleapis/google-api-go-client`, BSD-3-Clause, as for other GCP specs.
- Graph: `microsoftgraph/msgraph-metadata` carries an MIT LICENSE (checked), but its document
  is very large [VERIFY size]. Use an MCLE-authored excerpt, as `specs/azure/api/entra.json`.
- Firebase emulator routes: written from documented behaviour. `firebase/firebase-tools` is
  MIT (checked); no code is copied.
- Vendoring new specs needs owner approval (AGENTS.md).

## Cost against DESIGN §1.4

No start-up work and no idle memory until used. First signing per issuer generates RSA-2048,
about 0.1 to 1 s in release, more in debug [VERIFY]; a lazily filled, shared key avoids
repeats. The Entra token path is on many test start-ups, so measure it. Binary: a few hundred
KB for three facades and the engine [VERIFY]; `rsa` is already linked.

## Testing

All hermetic, no Docker, port 0:

- Engine tests: states, expiry by clock advance, refresh revocation, sandbox isolation.
- Official SDKs: boto3 plus `pycognito` for SRP, `firebase-admin` plus the REST calls, `msal`
  and `msgraph-sdk`; new test requirements need approval.
- Verify every issued token against the served JWKS with a standard library
  (`aws-jwt-verify` or PyJWT), including wrong audience and expired cases.
- IAM allow/deny for admin and Graph ops; faults on `InitiateAuth`; two sandboxes with the
  same username.
- Terraform: `aws_cognito_user_pool`, `azuread_application`, `google_identity_platform_config`
  [VERIFY the providers can be pointed at MCLE].

## Alternatives

- **Three independent facades with their own user stores:** duplicates lifecycle, hashing and
  token logic.
- **Keycloak or the Firebase emulator as a sidecar:** JVM/Node plus Docker; no shared IAM,
  coverage or sandboxes.
- **ES256 everywhere:** no new signer, but real products and many verifiers use RS256.
- **Unsigned tokens everywhere:** the usual reason local auth tests differ from production.

## Migration

New services are additive. One visible change: Azure access tokens become signed. Claims are
unchanged and `jwt_claims` ignores signatures, so existing principals resolve the same.

## PR breakdown

1. `RsaSigner`, Entra keys route, signed Azure tokens. *Accept:* a token verifies with the
   discovered JWKS; `DefaultAzureCredential` tests pass.
2. `engines/directory`, the SDK trait and `sandbox_hint`. *Accept:* engine and isolation tests.
3. Cognito pools: password flows and JWKS. *Accept:* sign up, confirm with the captured code,
   sign in, verify the token; IAM deny on `AdminCreateUser`.
4. SRP, OAuth endpoints, triggers, identity pools. *Accept:* Amplify-style sign-in; identity
   pool credentials are limited by the role.
5. Firebase Auth / Identity Platform. *Accept:* `firebase-admin` `verify_id_token` in emulator
   mode.
6. Graph applications and the registered-app checks. *Accept:* create app and secret through
   Graph, then `ClientSecretCredential` succeeds and a wrong secret fails.

## Open questions

1. New engine, or extend `mcle-identity`? **Recommend** an engine: it holds state.
2. Exact cloud issuer URLs, for verifiers that hard-code them? **Recommend** local by default,
   opt-in exact issuer for use with the `mcle tf`-style proxy and local CA.
3. TOTP and SMS MFA in the first version? **Recommend** TOTP only; reject the rest.
4. Should keys survive restart for persisted state? **Recommend** no; tokens are short-lived.
5. SRP big-integer arithmetic may need `crypto-bigint` as a direct dependency (present
   transitively through `Cargo.lock`). **Recommend** approving it over any hand-written arithmetic.
6. Strict mode for unregistered Azure clients? **Recommend** later, as an option.
