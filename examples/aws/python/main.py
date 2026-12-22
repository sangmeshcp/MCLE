"""SQS message -> Lambda function -> S3 object, against MCLE.

Run: mcle run --strict=L2 -- python main.py
"""

import io
import time
import zipfile

import boto3
from botocore.exceptions import ClientError

HANDLER = """
import boto3

def handler(event, context):
    s3 = boto3.client("s3")
    for record in event["Records"]:
        s3.put_object(Bucket="results", Key="result.txt", Body=record["body"].upper().encode())
"""


def zipped(name, source):
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as archive:
        archive.writestr(name, source)
    return buffer.getvalue()


def main():
    # AWS_ENDPOINT_URL, set by `mcle run`, points every client at the emulator.
    s3, sqs, lam = boto3.client("s3"), boto3.client("sqs"), boto3.client("lambda")

    s3.create_bucket(Bucket="results")
    queue = sqs.create_queue(QueueName="jobs")["QueueUrl"]
    arn = sqs.get_queue_attributes(QueueUrl=queue, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]
    lam.create_function(FunctionName="shout", Runtime="python3.12", Handler="app.handler",
                        Role="arn:aws:iam::000000000000:role/lambda",
                        Code={"ZipFile": zipped("app.py", HANDLER)}, Timeout=30)
    lam.create_event_source_mapping(EventSourceArn=arn, FunctionName="shout")

    sqs.send_message(QueueUrl=queue, MessageBody="hello")

    deadline = time.time() + 30
    while True:
        try:
            result = s3.get_object(Bucket="results", Key="result.txt")["Body"].read()
            break
        except ClientError:
            if time.time() > deadline:
                raise
            time.sleep(0.2)
    assert result == b"HELLO", result
    print("aws/python: OK")


if __name__ == "__main__":
    main()
