"""S3: one bucket and one small object.

verifies(L3): aws/s3: CreateBucket, PutObject, GetObject!NoSuchKey, ListObjectsV2
verifies(L3): aws/s3: DeleteObject, DeleteBucket
"""

import boto3

from common import PREFIX, REGION, Cleanup, expect_error


def main():
    s3 = boto3.client("s3", region_name=REGION)
    bucket, key = f"{PREFIX}-bucket", "parity/object.txt"
    with Cleanup() as cleanup:
        config = {} if REGION == "us-east-1" else {
            "CreateBucketConfiguration": {"LocationConstraint": REGION}}
        s3.create_bucket(Bucket=bucket, **config)
        cleanup.add(f"bucket {bucket}", s3.delete_bucket, Bucket=bucket)
        cleanup.add(f"object {bucket}/{key}", s3.delete_object, Bucket=bucket, Key=key)
        s3.put_object(Bucket=bucket, Key=key, Body=b"hello from parity", ContentType="text/plain")
        s3.get_object(Bucket=bucket, Key=key)["Body"].read()
        s3.list_objects_v2(Bucket=bucket)
        expect_error("NoSuchKey", s3.get_object, Bucket=bucket, Key="parity/never-made")
        s3.delete_object(Bucket=bucket, Key=key)
        cleanup.done(f"object {bucket}/{key}")
        s3.delete_bucket(Bucket=bucket)
        cleanup.done(f"bucket {bucket}")


if __name__ == "__main__":
    main()
