# S3 Files

File systems on S3 buckets, with their mount targets, access points, policies, synchronization
settings and tags, for code and Terraform that manage S3 Files. They are records: **nothing can
be mounted** and no data is synchronized.

The bucket must exist and the caller must be able to pass the role. Bucket versioning and the
role's permissions are not checked, and file system policies are not enforced.
