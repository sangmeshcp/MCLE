# 0068 — Defaults of IBM VPC file shares

Date: 2027-01-02 · Status: accepted

## Context

`create_share` leaves `access_control_mode` and `iops` optional.

## Decisions

- `access_control_mode` defaults to `security_group`: terraform-provider-ibm's documentation of
  `ibm_is_share` states it, and the IBM SDK marks `vpc` as deprecated.
- [VERIFY] `iops` defaults to 100 for the `dp2` profile. Neither the SDK nor the provider's
  documentation states the value the service picks when none is given.
