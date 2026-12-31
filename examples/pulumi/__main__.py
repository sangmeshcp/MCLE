"""A queue fed by a topic, a bucket with an object and a table, with plain AWS resources: nothing
here names the emulator."""
import json

import pulumi
import pulumi_aws as aws

queue = aws.sqs.Queue("orders")
topic = aws.sns.Topic("orders")
aws.sns.TopicSubscription("orders", topic=topic.arn, protocol="sqs", endpoint=queue.arn)
bucket = aws.s3.Bucket("receipts", force_destroy=True)
aws.s3.BucketObject("readme", bucket=bucket.id, key="readme.txt", content="hello")
table = aws.dynamodb.Table("orders", billing_mode="PAY_PER_REQUEST", hash_key="id",
                           attributes=[{"name": "id", "type": "S"}])
role = aws.iam.Role("worker", assume_role_policy=json.dumps({
    "Version": "2012-10-17",
    "Statement": [{"Effect": "Allow", "Principal": {"Service": "lambda.amazonaws.com"}, "Action": "sts:AssumeRole"}]}))

pulumi.export("bucket", bucket.id)
pulumi.export("queue", queue.url)
