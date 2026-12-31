# Module upgrade tests

Each cloud has a small module in two versions, `v1` and `v2`, and a configuration that calls it.
[`upgrade_test.go`](upgrade_test.go) applies `v1`, saves a snapshot, restores it into a new
emulator, plans `v2` and checks that each resource is created, updated, replaced or deleted as
listed. See [Module upgrades](../../docs/terraform.md#module-upgrades).

```sh
go test -v                          # all five clouds
go test -v -run 'TestUpgrade/aws$'  # one
```

It needs Go, `mcle` (on `PATH` or in `MCLE_BIN`) and Terraform (on `PATH` or in `TERRAFORM`).
`terraform init` downloads the providers. The sandboxes run with `--strict=L2`. CI does not run
this example.
