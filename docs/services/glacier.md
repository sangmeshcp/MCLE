# S3 Glacier

Vaults, archives, multipart uploads, archive and inventory retrieval jobs, vault notifications,
access policies and tags. Archive bytes are kept by the same object store as S3, and tree hashes
are checked as AWS checks them.

A retrieval job is complete as soon as it is started, whatever its tier, so there is nothing to
wait for; its topic is told at once. Vault access policies are stored and not enforced. Vault
lock, data retrieval policies, provisioned capacity, select jobs, ranged inventory retrieval and
job output to S3 are not served.
