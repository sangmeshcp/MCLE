# RFC 0019: Recording real clouds, and what L3 means

- Status: accepted (2026-12-27); built, not yet used on a real account
- Author: MCLE maintainers
- Affects: `mcle-cli` (`mcle record`, `mcle parity`), a new crate `mcle-parity`, `xtask`
  (`status` reads fixtures), `tests/parity/`. No change to `mcle-sdk`, engines or the gateway.
  Principle: wire parity beats internal elegance; every L3 claim needs a parity fixture.

## Motivation

DESIGN.md §12.1 defines L3 as behaviour that matches responses recorded from the real cloud. No
operation is L3 today, because nothing can record. Until then our claims rest on vendor documents
and SDK models, which do not say everything: which defaults a service fills in, which error wins
when two apply, what is left out of a response. One such case shipped in Firehose, where a time
zone that the service returns was missing from descriptions.

Recordings of a real account can hold secrets, so the design starts from what must not be kept.

## Design

### Recording

```sh
mcle record --cloud aws --out sqs.jsonl -- pytest tests/parity/scenarios/test_sqs.py
```

1. It is a separate command. `mcle start`, `run` and `tf` gain no way to reach a cloud.
2. It starts a proxy on loopback and runs the command with `HTTPS_PROXY` and a temporary CA in the
   variables SDKs read, as `mcle tf` does. The CA's key lives in memory and ends with the command.
3. For a host of the chosen cloud, the proxy ends the client's TLS, opens its own verified TLS
   connection to the real host, and passes the bytes on **unchanged**. Request signatures cover the
   host and body, so they stay valid. MCLE never holds, asks for or signs with credentials.
4. Any other host is tunnelled and not recorded.
5. It uses the user's real account: it can create resources and cost money. The command says so,
   names the account's hosts, and needs `--yes` when it is not run from a terminal.

### What is written

Allow-list, not search-and-replace. A value is written only if something says that it is safe:

| Part | Kept |
|---|---|
| Request | operation name, modelled members, a short list of headers that change behaviour (`If-Match`, `Content-Type`, `x-amz-*` conditions) |
| Response | status, modelled members, headers bound to modelled members |
| Never | `Authorization`, cookies, tokens, signatures, presigned query values, calls to token and metadata services, bodies that match no model |

Members the specs mark as secret (`smithy.api#sensitive`, `x-ms-secret`) become `<secret>`, as do
free-form payloads (object bodies, messages, secret values) unless the scenario sent that exact
value itself. Account, subscription, project, tenancy and principal identifiers, IP addresses and
generated names become numbered placeholders (`<account:1>`), the same one each time, so
relations between calls survive. A final scan for key formats and high-entropy strings **refuses
to write the file** if anything is left, naming the member and not the value.

Files are written with mode 0600. Nothing is uploaded. A person reviews a recording before
committing it; the pull request template gets a line for that.

### Checking

```sh
mcle parity check tests/parity/aws/sqs.jsonl
```

This sends the recorded calls, in order, to a fresh MCLE with the clock set to the recording's,
feeding back MCLE's own identifiers through the placeholders. It compares status, error code, which
members are present and their values. Differences print as a list. A fixture can allow one, with a
reason: `allow: [{path, why}]`. Unused allowances fail.

An operation is L3 when it is called in a passing fixture, covering one success and each error the
fixture's scenario names, with no allowance on that operation. `verifies(L3)` markers in the
scenario name the operations, and `xtask status` checks them against the fixture.

CI only checks fixtures. It never records and holds no cloud credentials.

### Security review

| Risk | Answer |
|---|---|
| A secret is committed | allow-list, secret traits, refusal on a final scan, review before commit |
| The proxy is used by another program | loopback, random port, a per-run proxy password |
| The CA is trusted afterwards | never installed in a trust store; key only in memory |
| Traffic to the cloud is intercepted upstream | the system's roots, no option to turn verification off |
| A scenario deletes real things | scenarios only touch names with a run prefix; a cleanup step runs last; no built-in scenario lists and deletes |
| Vendor terms | recordings hold interface facts about our own account's calls. [VERIFY] each cloud's terms before publishing its fixtures |

### Order

1. `mcle-parity`: format, redaction, check, with invented recordings as test data.
2. `mcle record`, tested against a second MCLE standing in for the cloud.
3. Scenarios for S3, SQS and IAM. **The owner records them with their own account.** Then the other
   clouds, one service each.

No new dependency: `rustls`, `rcgen` and `hyper` are already here. Trusted roots are read from
`SSL_CERT_FILE` or the system's certificate file; without one, recording refuses to start.

## Alternatives

- **Record in tests with an SDK hook.** One hook per language and SDK, and it sees parsed values
  rather than what was sent.
- **Filter out known secrets.** Fails open: a new secret field is kept until someone notices.
- **Use another project's recorded snapshots.** Their licences and formats differ, they cover AWS
  only, and we could not record again after a change.
- **Answer from recordings in `mcle start`.** Useful for services MCLE lacks, but a reply that
  ignores its request would count as emulation. Left out; it could be a later RFC, reported as L0.

## Migration

None. The levels of existing operations do not change until a fixture backs them.
