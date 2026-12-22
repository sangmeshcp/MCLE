// SQS message -> Lambda function -> S3 object, against MCLE.
//
// Run: mcle run --strict=L2 -- node main.js
import assert from "node:assert/strict";
import { CreateFunctionCommand, InvokeCommand, LambdaClient, waitUntilFunctionActive } from "@aws-sdk/client-lambda";
import { CreateBucketCommand, GetObjectCommand, PutObjectCommand, S3Client } from "@aws-sdk/client-s3";
import {
  CreateQueueCommand, DeleteMessageCommand, ReceiveMessageCommand, SendMessageCommand, SQSClient,
} from "@aws-sdk/client-sqs";
import { zip } from "./zip.js";

const HANDLER = `exports.handler = async (event) => ({ result: event.text.toUpperCase() });`;

// AWS_ENDPOINT_URL, set by \`mcle run\`, points every client at the emulator.
const s3 = new S3Client({ forcePathStyle: true });
const sqs = new SQSClient();
const lambda = new LambdaClient();

await s3.send(new CreateBucketCommand({ Bucket: "results" }));
const { QueueUrl } = await sqs.send(new CreateQueueCommand({ QueueName: "jobs" }));
await lambda.send(new CreateFunctionCommand({
  FunctionName: "shout", Runtime: "nodejs22.x", Handler: "index.handler",
  Role: "arn:aws:iam::000000000000:role/lambda", Code: { ZipFile: zip({ "index.js": HANDLER }) },
}));
await waitUntilFunctionActive({ client: lambda, maxWaitTime: 30, minDelay: 1 }, { FunctionName: "shout" });

await sqs.send(new SendMessageCommand({ QueueUrl, MessageBody: "hello" }));
const { Messages = [] } = await sqs.send(new ReceiveMessageCommand({ QueueUrl, WaitTimeSeconds: 5 }));
for (const message of Messages) {
  const { Payload } = await lambda.send(new InvokeCommand({
    FunctionName: "shout", Payload: JSON.stringify({ text: message.Body }),
  }));
  const { result } = JSON.parse(Buffer.from(Payload).toString());
  await s3.send(new PutObjectCommand({ Bucket: "results", Key: "result.txt", Body: result }));
  await sqs.send(new DeleteMessageCommand({ QueueUrl, ReceiptHandle: message.ReceiptHandle }));
}

const object = await s3.send(new GetObjectCommand({ Bucket: "results", Key: "result.txt" }));
assert.equal(await object.Body.transformToString(), "HELLO");
console.log("aws/node: OK");
