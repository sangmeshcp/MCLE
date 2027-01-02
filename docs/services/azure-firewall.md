# Azure Firewall

Firewalls, firewall policies and rule collection groups through `Microsoft.Network`. This is
the control plane only: **no traffic is filtered**.

- **Firewalls** need an `ipConfigurations` entry whose subnet exists and is named
  `AzureFirewallSubnet`; named public IP addresses must exist and belong to one firewall. The
  private address is the first usable one of the subnet. Classic rule collections and a
  firewall policy cannot be combined, and a Premium policy needs a Premium firewall.
- **Policies** default to `Standard` with threat intelligence `Alert`. A base policy must
  exist and the chain cannot loop. `intrusionDetection` and `transportSecurity` need Premium.
  A policy reports its rule collection groups, firewalls and child policies, and cannot be
  deleted while a firewall or child policy uses it.
- **Rule collection groups** check priorities (100 to 65000, unique among a policy's groups
  and among a group's collections), collection actions and each rule's required members. A
  collection holds one rule type; NAT rules go in NAT collections.

Not implemented: packet capture, learned prefixes, policy drafts, deployments and IDPS
signatures. IP groups, FQDN tags and virtual hubs named by rules or firewalls are not checked.
