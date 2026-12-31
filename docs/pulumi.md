# Pulumi

Run `pulumi` under `mcle run --proxy` and a program with plain providers, naming no endpoint,
is applied to the emulator:

```sh
export PULUMI_BACKEND_URL="file://$PWD/.pulumi-state" PULUMI_CONFIG_PASSPHRASE=""
mkdir -p .pulumi-state
mcle run --proxy -- sh -ec 'pulumi stack init test && pulumi up --yes'
```

`--proxy` gives the command the HTTPS proxy and temporary CA that `mcle tf` gives, so the
providers' default endpoints reach MCLE. The instance ends with the command, so keep `up`,
checks and `destroy` in one `mcle run`, or start one with `mcle start` and keep it.

## What is tested

[examples/pulumi](https://github.com/sangmeshcp/MCLE/tree/main/examples/pulumi) applies an SQS
queue subscribed to an SNS topic, an S3 bucket with an object, a DynamoDB table and an IAM role,
checks that a second preview plans no change, and destroys them. It was run once by hand, with
Pulumi 3.215.0, `pulumi` 3.283.0 and `pulumi-aws` 7.58.0 for Python, under `--strict=L2`. **It is
not run in CI**, and no other provider, language or Pulumi version has been tried.

Hosts that are not a cloud's, such as those Pulumi downloads provider plugins from, are passed on as
usual.
