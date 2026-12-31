# Seed file

`mcle.seed.yaml` creates storage, secrets, queues, topics, permissions and one function on each
cloud when MCLE starts:

```sh
mcle start --seed-file mcle.seed.yaml
```

The `aws`, `azure`, `gcp`, `oci` and `ibm` directories hold the functions' code. The keys are
described in the [guide](../../docs/seeding.md).
