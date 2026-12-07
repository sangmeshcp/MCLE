# 0040 — The DNS engine and server

Date: 2026-12-07 · Status: accepted

Applications create DNS records through their cloud's API and then expect to resolve them.
Each cloud's DNS service stored records in its own shape, and nothing answered DNS queries.

## Decision

- **`engines/dns`** holds zones with record sets in presentation format (`10 mail.example.com.`,
  `"v=spf1 -all"`). Each DNS facade republishes its zones after every successful change, under
  a key prefix of its own (`aws/`, `azure/dns/`, `azure/privatedns/`, `gcp/`, `oci/`, `ibm/`),
  and removes zones that were deleted. The facades keep their own stores, so their APIs do not
  change.
- **`wire/dns`** answers queries over UDP and TCP on one port. The `WireServer` trait hands
  over a TCP listener; the server binds UDP on the same address itself, so the SDK trait does
  not change.
- **Hand-written codec.** DESIGN §7.3 names `hickory-server`, but an authoritative server for
  test zones needs only message parsing, name compression on input and ten record types. The
  codec is a few hundred lines with no new dependencies and keeps the startup budget.
- **Resolution.** The most specific zone wins; zones of the same name from different clouds are
  merged. CNAMEs are followed within the zones, wildcards match below their closest encloser,
  missing names return `NXDOMAIN` with the zone's SOA, and names outside every zone return
  `REFUSED`. Private zones are served like public ones, since everything runs on one host.
- **Default sandbox.** DNS queries carry no credentials, so the server answers from the
  default sandbox.
- **Port 5353** under `mcle start`, as DESIGN §7.4 says. Port 53 needs privileges and usually
  has a resolver on it; `--dns-port 53` is available where it does not.

## Consequences

- Route 53 alias records are served as CNAMEs to their target rather than as the target's
  address records.
- DNSSEC, zone transfers, dynamic updates and EDNS options other than the payload size are not
  supported.
