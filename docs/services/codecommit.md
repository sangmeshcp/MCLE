# CodeCommit

Repositories, branches, commits, files, merges, pull requests, comments and triggers through the
CodeCommit API. Blob, tree and commit ids are git's own SHA-1 ids.

## No git protocol

`git clone`, `fetch` and `push` are not served: the clone URLs in the repository metadata are in
AWS's form and do not resolve here. Read and write repositories through the API, the SDKs or the
`aws codecommit` commands.

## Merges

Merges work on whole files, which is CodeCommit's `FILE_LEVEL` default: a file changed differently
on both sides is a conflict, which `ACCEPT_SOURCE` or `ACCEPT_DESTINATION` settles.
`LINE_LEVEL`, `AUTOMERGE` and `conflictResolution` are refused, as are approval rules.

## Triggers

A branch being made, moved or deleted tells the repository's SNS topics and Lambda functions, as
`codecommit.amazonaws.com`. A notification the destination refuses is dropped;
`TestRepositoryTriggers` reports why.
