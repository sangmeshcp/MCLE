# 0095 — CloudFront Functions, serving distributions, Lambda@Edge

Date: 2027-01-01 · Status: accepted

## Why

Teams test edge code against a shared AWS account, where `CreateFunction` and `TestFunction`
are throttled. MCLE stored CloudFront configuration and ran none of it.

## Functions

- A CloudFront Function runs in a Node.js process of the existing process runtime, inside a `vm`
  context that has only what the CloudFront runtime documents. `vm` is not a security boundary;
  the process is the same kind of boundary Lambda functions have here.
- No second JavaScript engine is added. Syntax refused by `cloudfront-js-1.0` is found by a
  tokenizer for the few constructs teams are likely to use; everything else Node accepts runs.
- A key value store's contents are handed to the function with its event. The control plane
  (`cloudfront`) and the data plane (`cloudfrontkeyvaluestore`, a new service crate because it
  has its own signing name and endpoint) share CrudEngine records.

## Serving

- The AWS adapter moves a request whose `Host` is a distribution's domain name or alias under
  `/_aws-cloudfront/{Host}`, as it does for load balancers. The routes are described in an
  MCLE-authored model, `specs/aws/api/cloudfront-viewer.json`, and need no IAM action.
- S3 origins are read with an internal `GetObject`. Before it, the facade judges the bucket
  policy as CloudFront would be judged (service principal with `AWS:SourceArn`, or the origin
  access identity), whatever `--iam` says. The internal read is then made as the bucket's
  account so that enforcement does not ask for a caller's credentials.
- Custom origins go through the existing `egress` rules, so no request leaves the machine.
- The cache is a namespace of the state store, so a sandbox reset clears it.
- Lambda@Edge is invoked through the function host by version ARN; CloudFront does not depend
  on the Lambda crate and reads its records to check associations.

## To verify against AWS [VERIFY]

- How `TestFunction` reports an origin chosen by a helper (`origin` in `FunctionOutput` here).
- Casing of header keys in Lambda@Edge events, and the statuses for a failing or invalid edge
  function (503 and 502 here).
- Whether a failed `origin-request` function triggers origin failover (it does not here).
- The error code for a function association that names a missing or unpublished function.
