// Queue message -> Azure Function (HTTP trigger) -> blob, against MCLE.
//
// Azure Functions run HTTP triggers only in MCLE, so this program reads the queue and calls
// the function itself.
//
// Run: mcle run --strict=L2 -- node main.js
import assert from "node:assert/strict";
import { request } from "node:http";
import { WebSiteManagementClient } from "@azure/arm-appservice";
import { StorageManagementClient } from "@azure/arm-storage";
import { ClientSecretCredential } from "@azure/identity";
import { BlobServiceClient, StorageSharedKeyCredential as BlobKey } from "@azure/storage-blob";
import { QueueServiceClient, StorageSharedKeyCredential as QueueKey } from "@azure/storage-queue";
import { zip } from "./zip.js";

const FUNCTION = `module.exports = async function (context, req) {
  context.res = { status: 200, body: { result: req.body.text.toUpperCase() } };
};`;

const BINDINGS = {
  bindings: [
    { type: "httpTrigger", direction: "in", name: "req", methods: ["post"], authLevel: "anonymous" },
    { type: "http", direction: "out", name: "res" },
  ],
};

const env = process.env;
const emulator = new URL(env.MCLE_ENDPOINT);

// Sends a request for an Azure host name to the emulator.
function post(host, path, body, type) {
  return new Promise((resolve, reject) => {
    const req = request({
      host: emulator.hostname, port: emulator.port, path, method: "POST",
      headers: { Host: host, "Content-Type": type, "Content-Length": Buffer.byteLength(body) },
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

const credential = new ClientSecretCredential(env.AZURE_TENANT_ID, env.AZURE_CLIENT_ID, env.AZURE_CLIENT_SECRET,
  { authorityHost: env.AZURE_AUTHORITY_HOST, disableInstanceDiscovery: true });
const arm = {
  endpoint: env.AZURE_RESOURCE_MANAGER_ENDPOINT,
  credentialScopes: ["https://management.azure.com/.default"],
};
const storage = new StorageManagementClient(credential, env.AZURE_SUBSCRIPTION_ID, arm);
const web = new WebSiteManagementClient(credential, env.AZURE_SUBSCRIPTION_ID, arm);

const account = "mcledemonode";
await storage.storageAccounts.beginCreateAndWait("demo", account,
  { location: "eastus", kind: "StorageV2", sku: { name: "Standard_LRS" } });
const { keys } = await storage.storageAccounts.listKeys("demo", account);
await storage.blobContainers.create("demo", account, "results", {});

// The data-plane clients keep Azure's host names; MCLE is their HTTP proxy.
const proxy = { proxyOptions: { host: `http://${emulator.hostname}`, port: Number(emulator.port) } };
const queues = new QueueServiceClient(`http://${account}.queue.core.windows.net`,
  new QueueKey(account, keys[0].value), proxy);
const blobs = new BlobServiceClient(`http://${account}.blob.core.windows.net`,
  new BlobKey(account, keys[0].value), proxy);
const queue = queues.getQueueClient("jobs");
await queue.create();
const result = blobs.getContainerClient("results").getBlockBlobClient("result.txt");

await web.webApps.beginCreateOrUpdateAndWait("demo", "mcle-demo-node",
  { location: "eastus", kind: "functionapp,linux" });
await web.webApps.updateApplicationSettings("demo", "mcle-demo-node",
  { properties: { FUNCTIONS_WORKER_RUNTIME: "node" } });
await post("mcle-demo-node.scm.azurewebsites.net", "/api/zipdeploy", zip({
  "host.json": '{"version": "2.0"}',
  "shout/function.json": JSON.stringify(BINDINGS),
  "shout/index.js": FUNCTION,
}), "application/zip");

await queue.sendMessage("hello");
const { receivedMessageItems } = await queue.receiveMessages();
for (const message of receivedMessageItems) {
  const response = await post("mcle-demo-node.azurewebsites.net", "/api/shout",
    JSON.stringify({ text: message.messageText }), "application/json");
  const text = JSON.parse(response).result;
  await result.upload(text, Buffer.byteLength(text));
  await queue.deleteMessage(message.messageId, message.popReceipt);
}

assert.equal((await result.downloadToBuffer()).toString(), "HELLO");
console.log("azure/node: OK");
