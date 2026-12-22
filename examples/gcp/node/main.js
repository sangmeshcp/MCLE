// Pub/Sub message -> Cloud Function -> Cloud Storage object, against MCLE.
//
// The clients use their REST transport (`fallback: true`), which MCLE serves for all of them.
// The last step uses the default Pub/Sub client, which speaks gRPC.
//
// Run: mcle run --strict=L2 -- node main.js
import assert from "node:assert/strict";
import { request } from "node:http";
import { v2 } from "@google-cloud/functions";
import { PubSub, v1 } from "@google-cloud/pubsub";
import { Storage } from "@google-cloud/storage";
import { PassThroughClient } from "google-auth-library";
import { zip } from "./zip.js";

const FUNCTION = `const functions = require('@google-cloud/functions-framework');
functions.http('shout', (req, res) => res.json({ result: req.body.text.toUpperCase() }));`;

const emulator = new URL(process.env.MCLE_ENDPOINT);
const project = process.env.GOOGLE_CLOUD_PROJECT;
const rest = {
  fallback: true, protocol: "http", apiEndpoint: emulator.hostname, port: Number(emulator.port),
  projectId: project, authClient: new PassThroughClient(), // MCLE needs no credentials
};
const publisher = new v1.PublisherClient(rest);
const subscriber = new v1.SubscriberClient(rest);
const functions = new v2.FunctionServiceClient(rest);

// Set the endpoint in code: with STORAGE_EMULATOR_HOST set, this client leaves out the
// `/storage/v1` path.
delete process.env.STORAGE_EMULATOR_HOST;
const storage = new Storage({
  apiEndpoint: process.env.MCLE_ENDPOINT, projectId: project, authClient: new PassThroughClient(),
});
const [bucket] = await storage.createBucket("mcle-results-node");
const [topic] = await publisher.createTopic({ name: `projects/${project}/topics/jobs` });
const [subscription] = await subscriber.createSubscription(
  { name: `projects/${project}/subscriptions/jobs-sub`, topic: topic.name });

const parent = `projects/${project}/locations/us-central1`;
const [upload] = await functions.generateUploadUrl({ parent });
const uploaded = await fetch(upload.uploadUrl,
  { method: "PUT", body: zip({ "index.js": FUNCTION }), headers: { "content-type": "application/zip" } });
assert.ok(uploaded.ok, `upload: ${uploaded.status}`);
const [operation] = await functions.createFunction({
  parent, functionId: "shout",
  function: {
    buildConfig: { runtime: "nodejs22", entryPoint: "shout", source: { storageSource: upload.storageSource } },
  },
});
const [fn] = await operation.promise();

await publisher.publish({ topic: topic.name, messages: [{ data: Buffer.from("hello") }] });
const [{ receivedMessages }] = await subscriber.pull({ subscription: subscription.name, maxMessages: 1 });

// The function's URL has its own host name, so send it to MCLE with that name as Host.
const url = new URL(fn.serviceConfig.uri);
for (const { ackId, message } of receivedMessages) {
  const response = await post(url.host, "/", JSON.stringify({ text: Buffer.from(message.data).toString() }));
  await bucket.file("result.txt").save(JSON.parse(response).result, { resumable: false });
  await subscriber.acknowledge({ subscription: subscription.name, ackIds: [ackId] });
}

const [result] = await bucket.file("result.txt").download();
assert.equal(result.toString(), "HELLO");

// PUBSUB_EMULATOR_HOST, which `mcle run` sets, points this client at MCLE.
const pubsub = new PubSub({ projectId: project });
const [events] = await pubsub.createTopic("events");
const [listener] = await events.createSubscription("events-sub");
const received = new Promise((resolve, reject) => {
  listener.on("message", (message) => { message.ack(); resolve(message.data.toString()); });
  listener.on("error", reject);
});
await events.publishMessage({ data: Buffer.from(result.toString()) });
assert.equal(await received, "HELLO");
await listener.close();
await pubsub.close();
console.log("gcp/node: OK");

// Node's fetch does not allow overriding Host.
function post(host, path, body) {
  return new Promise((resolve, reject) => {
    const req = request({
      host: emulator.hostname, port: emulator.port, path, method: "POST",
      headers: { Host: host, "Content-Type": "application/json", "Content-Length": Buffer.byteLength(body) },
    }, (res) => {
      const chunks = [];
      res.on("data", (c) => chunks.push(c));
      res.on("end", () => {
        const text = Buffer.concat(chunks).toString();
        res.statusCode < 300 ? resolve(text) : reject(new Error(`${res.statusCode} ${text}`));
      });
    });
    req.on("error", reject);
    req.end(body);
  });
}
