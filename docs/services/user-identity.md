# User sign-up and sign-in

Not in 0.2.0: this is in [Unreleased](../../CHANGELOG.md#unreleased).

MCLE runs the identity services an application uses for its own users. For the credentials of
workloads and CI jobs, see [Identity](../identity.md).

## Amazon Cognito user pools

```python
idp = boto3.client("cognito-idp", endpoint_url="http://localhost:4700", region_name="us-east-1")
pool = idp.create_user_pool(PoolName="app", AutoVerifiedAttributes=["email"])["UserPool"]["Id"]
client = idp.create_user_pool_client(
    UserPoolId=pool, ClientName="web",
    ExplicitAuthFlows=["ALLOW_USER_PASSWORD_AUTH", "ALLOW_USER_SRP_AUTH", "ALLOW_REFRESH_TOKEN_AUTH"],
)["UserPoolClient"]["ClientId"]
idp.sign_up(ClientId=client, Username="ann", Password="Passw0rd!",
            UserAttributes=[{"Name": "email", "Value": "ann@example.com"}])
```

The confirmation code is in the mailbox; nothing is sent:

```sh
curl http://localhost:4700/_mcle/mailbox
```

### Verifying tokens

ID and access tokens are RS256 JWTs. Each pool has its own key, served with a discovery
document:

```
http://localhost:4700/<poolId>/.well-known/jwks.json
http://localhost:4700/<poolId>/.well-known/openid-configuration
```

The issuer is `http://localhost:4700/<poolId>` (the address the token was asked for on). Use it
as the issuer of an API Gateway JWT authorizer, with the client id as audience. A verifier
that hard-codes AWS's issuer needs `MCLE_EXACT_ISSUERS=1`, which makes it
`https://cognito-idp.<region>.amazonaws.com/<poolId>`; reaching the keys at that name then
needs your own proxy, and API Gateway authorizers in MCLE cannot fetch them.

Keys are made on first use and do not survive a restart.

### What works

- `USER_PASSWORD_AUTH`, `USER_SRP_AUTH` (Amplify's default), `ADMIN_USER_PASSWORD_AUTH` and
  refresh, with client secrets and `SECRET_HASH`.
- `NEW_PASSWORD_REQUIRED`, `SOFTWARE_TOKEN_MFA` and `MFA_SETUP` challenges.
- Groups with roles and precedence, which appear in the tokens.
- The Lambda triggers `PreSignUp`, `PostConfirmation`, `PreAuthentication`,
  `PostAuthentication`, `PreTokenGeneration` (version 1) and `CustomMessage`.
- `/oauth2/authorize`, `/login`, `/oauth2/token` (authorization code with PKCE, refresh and
  client credentials), `/oauth2/userInfo`, `/oauth2/revoke` and `/logout`. These are on MCLE's
  own address, not on the pool's domain; the client id says which pool.
- `PreventUserExistenceErrors`.

### Access control

Under `--iam enforce`, administrative operations are checked against the user pool's ARN.
Sign-up, sign-in and the operations that take an access token need no IAM permission, as on
AWS. Giving a group a role needs `iam:PassRole` on it.

A public call from a test [sandbox](../testing.md) needs no extra header: the client id, or the
pool id in the path, says which sandbox it belongs to.

What one sandbox issues is of that sandbox only. A registered application's client id is not an
unregistered one anywhere else: asking another sandbox for a token with it is refused, also from
the managed identity endpoints. Identity pool credentials are refused outside their sandbox under
`--iam enforce`.

## Amazon Cognito identity pools

`GetId` and `GetCredentialsForIdentity` hand out temporary credentials that work against the
rest of MCLE, for guests (when the pool allows them) and for users of a user pool the identity
pool names in `CognitoIdentityProviders`. The role comes from `SetIdentityPoolRoles`; its
trust policy must let `cognito-identity.amazonaws.com` assume it with
`sts:AssumeRoleWithWebIdentity`, and the usual `aud` and `amr` conditions are evaluated.
Under `--iam enforce` the credentials carry the role's permissions and no more.

### Differences from AWS

Options MCLE does not implement are rejected, not ignored: custom authentication, SMS and
email MFA, devices, passkeys, external identity providers, the implicit flow and advanced
security. The full list is in [known gaps](../known-gaps.md).

## Identity Platform and Firebase Authentication

Point the Firebase SDKs at MCLE as they would be pointed at the Auth emulator:

```sh
export FIREBASE_AUTH_EMULATOR_HOST=localhost:4700
```

Without the SDKs, the same calls are served at `/v1/accounts:*` and `/v1/projects/{project}/accounts*`,
and `/securetoken/v1/token` (or `/securetoken.googleapis.com/v1/token`) refreshes a session.

Served: email/password and anonymous sign-up and sign-in, profile changes, deletion, email
verification and password reset (the messages are in the mailbox, and the codes also under
`/emulator/v1/projects/{project}/oobCodes`), and the Admin SDK's user management including
custom claims, disabling and token revocation. `DELETE
/emulator/v1/projects/{project}/accounts` clears a project.

ID tokens are always signed (RS256, issuer `https://securetoken.google.com/{project}`); the keys
are at `/service_accounts/v1/jwk/securetoken@system.gserviceaccount.com`. A call that names no
project is for `MCLE_FIREBASE_PROJECT` (default `mcle-project`): the API key does not choose it.
In a test sandbox, use the sandbox's access key as the API key.

Under `--iam enforce` the admin calls need `firebaseauth.users.*` on the project. An unknown
address and a wrong password get the same answer, `INVALID_LOGIN_CREDENTIALS`, and a reset
request for an unknown address succeeds, as with email enumeration protection on.

## Entra app registrations (Microsoft Graph)

`/v1.0/applications`, `servicePrincipals`, app role assignments, `users`, `groups` and `me`.
Every call needs a Graph access token that MCLE signed, for example:

```sh
TOKEN=$(curl -s -X POST http://localhost:4700/<tenant>/oauth2/v2.0/token \
  -d grant_type=client_credentials -d client_id=admin -d client_secret=any \
  -d scope=https://graph.microsoft.com/.default | jq -r .access_token)
curl -H "Authorization: Bearer $TOKEN" http://localhost:4700/v1.0/applications \
  -H 'content-type: application/json' -d '{"displayName": "api"}'
```

A client id that is **not** registered still gets an app-only token for any secret, as before.
A **registered** application is checked: its secrets (`addPassword`), its redirect URIs, the
grant it asks for and whether its service principal is enabled. It can sign users in with the
authorization code flow (PKCE, `S256`), the device code flow and `userinfo`, which MSAL drives
over MCLE's HTTPS listener. The managed identity endpoints refuse a registered application's id.

### Access control

Under `--iam enforce`, Graph calls are judged on the application permissions assigned to the
caller's service principal (app role assignments on Microsoft Graph): `Application`, `User` and
`Group` `Read.All` / `ReadWrite.All`, `Directory.Read.All` and
`AppRoleAssignment.ReadWrite.All`. Other Graph permissions cannot be assigned. As with Azure
RBAC, a sandbox in which no Graph permission has been assigned to anyone is not modelled, so the
first assignment can be made; from then on only what is assigned is allowed. Delegated (user)
tokens are refused for these calls, except `/me`.


## AWS IAM Identity Center

`sso-admin` and `identitystore` manage the workforce side: one instance per account (already
enabled), permission sets with AWS managed, customer managed and inline policies and a
permissions boundary, account assignments, provisioning, and the identity store's users, groups
and memberships. An assignment or provisioning request answers `IN_PROGRESS` and its status call
then reports `SUCCEEDED`, or `FAILED` when the principal does not exist.

This is a control plane only. There is no access portal or SSO OIDC sign-in, assignments grant
no credentials, and no `AWSReservedSSO_` role appears in IAM. Applications and trusted token
issuers are not implemented.
