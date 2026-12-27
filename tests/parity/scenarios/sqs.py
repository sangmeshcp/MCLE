"""SQS: one queue and one message.

verifies(L3): aws/sqs: CreateQueue, GetQueueUrl!QueueDoesNotExist, GetQueueAttributes
verifies(L3): aws/sqs: SendMessage, ReceiveMessage, DeleteMessage, DeleteQueue
"""

import time

import boto3

from common import PREFIX, REGION, Cleanup, expect_error


def main():
    sqs = boto3.client("sqs", region_name=REGION)
    name = f"{PREFIX}-queue"
    with Cleanup() as cleanup:
        url = sqs.create_queue(QueueName=name, Attributes={"VisibilityTimeout": "45"})["QueueUrl"]
        cleanup.add(f"queue {name}", sqs.delete_queue, QueueUrl=url)
        time.sleep(1)  # A new queue may be used after a second.
        sqs.get_queue_url(QueueName=name)
        sqs.get_queue_attributes(QueueUrl=url, AttributeNames=["QueueArn", "VisibilityTimeout"])
        sqs.send_message(QueueUrl=url, MessageBody="hello from parity")
        for _ in range(6):
            if messages := sqs.receive_message(QueueUrl=url, WaitTimeSeconds=10).get("Messages"):
                break
        else:
            raise AssertionError("the message did not arrive")
        sqs.delete_message(QueueUrl=url, ReceiptHandle=messages[0]["ReceiptHandle"])
        sqs.delete_queue(QueueUrl=url)
        cleanup.done(f"queue {name}")
        expect_error("AWS.SimpleQueueService.NonExistentQueue", sqs.get_queue_url,
                     QueueName=f"{PREFIX}-never-made")


if __name__ == "__main__":
    main()
